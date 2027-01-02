# Plumb: deterministic assurance for AI-written code

*Whitepaper for regulated engineering teams · Draft v0.1 · December 2026*

**Status.** Plumb is a pre-alpha prototype. This paper sets out its design and plan. It reports no measured results from Plumb itself; every figure below comes from the third-party sources listed at the end.

## Executive summary

AI coding agents have made code abundant, and verifying it is now the constraint. In JetBrains’ 2026 survey, 58% of respondents said they spend more time reviewing agent-written code and 42% said they spend more time correcting or rewriting it. In a LeadDev survey of 377 engineers and leaders, sponsored by the vendor CodeRabbit, seven in ten said they approve AI-generated code they do not fully understand, and 47% of teams ask the agent that wrote the code to review it as well.

Plumb is a single-binary command-line tool that inspects the change itself (the git diff, including uncommitted and untracked files) with deterministic rules, and writes an evidence record on every run. It uses no language model and no network. It reports what it can prove and downgrades to a warning when it is unsure.

For a regulated firm such as a UK insurer, the goal is control rather than speed: named owners for sensitive areas of the codebase, a policy that a change cannot quietly weaken, and an audit trail of what was checked, against which policy, at which commit. Plumb supports human review and accountable owners. It does not replace them.

## 1. The problem

### 1.1 Review is the bottleneck

- JetBrains’ 2026 Developer Ecosystem report: more than half of respondents use coding agents for over 60% of their work tasks; 58% spend more time reviewing the output, 42% more time correcting or rewriting it, and 46% say their sense of code ownership has fallen over the past year.
- LeadDev’s AI Code Review Report 2026: 45% name review capacity as their biggest delivery bottleneck; only 26% are very confident they understand an AI-generated change as well as a human-written one; only 18% say reviewers regularly have enough context to judge a change’s architectural impact; only 14% of organisations have clearly defined, consistently applied review standards for AI-generated code.

Caveat: the LeadDev survey is small and was sponsored by a company that sells AI code review. Treat its figures as indicative.

### 1.2 Agents widen the attack surface

- The Cloud Security Alliance reports that coding agents increasingly run package installs on their own in default configurations and treat the registry as authoritative.
- The same body describes the TeamPCP campaign, active since at least March 2026: over 400 poisoned package versions across 170+ npm and PyPI packages, an estimated 518 million cumulative downloads, and the first documented attack to use agent configuration files (.claude/settings.json, .vscode/tasks.json) as a persistence mechanism.
- .NET is not exempt. In February 2026 a package called StripeApi.Net impersonated the official Stripe.net library and stole API tokens, and another look-alike used a Cyrillic character in place of a Latin letter. Socket’s guidance for organisations is to restrict which NuGet feeds developers may use and to review third-party packages whose build scripts can run commands.

### 1.3 Trust is conditional

In Stack Overflow’s 2026 survey, 48% of respondents trust AI output only when they can verify it. Verification therefore has to be cheap, objective and repeatable, or it will be skipped.

### 1.4 Accountability is blurred

LeadDev asked who is accountable when one agent writes code, another reviews it and automation merges it: 48% said the person who requested the change, 14% the person who approved it.

## 2. Where existing approaches fit

| Approach | Strength | Limit |
|---|---|---|
| LLM code reviewers (e.g. CodeRabbit) | Understand context and intent | Probabilistic; 47% of teams let the writing agent review its own work. CodeRabbit reports growing from $10M to $100M in annual recurring revenue in just over a year, which shows the demand |
| Agent-runtime governance (e.g. the open-source Assay CLI) | Policy over what an agent does at tool-call level, CI gates, evidence bundles | Governs behaviour at run time, not the content of the resulting change |
| Agent sandboxes (e.g. Docker’s local sandboxes) | Limit blast radius while an agent runs | Do not judge the diff that comes out |
| Supply-chain scanners (e.g. Aikido) | Detect and block risky packages | Package-centric; no per-area policy or change-level evidence |
| Compilers, tests, package-manager audits | Catch compile errors, regressions, known vulnerabilities | Do not see tampered CI or agent config, weakened tests, or look-alike packages |

The gap: deterministic, offline, diff-level checks that an agent can read, a reviewer can trust and a compliance function can evidence. Plumb is aimed at that gap and is designed to sit alongside the tools above, not replace them.

## 3. Design principles

1. **Deterministic first.** The same input gives the same result. No model in the loop.
2. **Prove, don’t guess.** Each finding names a rule and gives a reason. Where a rule cannot be sure, it warns instead of failing.
3. **Offline by default.** Source code never leaves the machine.
4. **One fast binary.** Cheap enough to run on every agent edit and in CI. (Measured on one Windows machine: 0.9 seconds for 1,000 changed source files; see ROADMAP.md.)
5. **Policy from the trusted base.** The policy is read from the merge-base commit, so a change cannot weaken the rules it is checked against.
6. **Evidence by default.** Every run can leave a record.
7. **Readable by agents and people.** Plain output for reviewers; JSON and exit codes for agents and pipelines.

## 4. How Plumb works

**Input.** Plumb compares the working tree with the merge-base of a base branch and HEAD, including staged, unstaged and untracked files, so it sees what an agent has produced before any commit.

**Rules.**

| Rule | Status | What it catches |
|---|---|---|
| risky-file | Shipped | Changes to agent config, editor tasks, CI definitions, package-manager config, MSBuild and .NET tool manifests, git hooks and Plumb’s own policy file |
| protected-path | Shipped | Changes under paths the policy assigns to a named owner |
| nuget-package | Shipped | New or changed NuGet packages: blocked, non-ASCII and look-alike names, floating versions, downgrades |
| nuget-source | Shipped | New package sources in nuget.config: not on the allowed list, plain http, local folders, cleartext passwords |
| migration-edited | Shipped | EF Core, Flyway and Prisma migrations that are already in the base branch and were edited, deleted or renamed |
| nested-repo | Shipped | Folders that are git repositories of their own: Plumb says that it did not check them |
| weakened-test | Shipped | C# tests (xUnit, NUnit, MSTest) that were skipped or removed, that lost assertions, or whose assertions cannot fail any more |
| policy-change | Shipped | Waivers that a change adds to plumb.toml, and a plumb.toml that no longer works |
| money-type, time-handling, rounding | Planned | Domain invariants in configured paths, such as decimal replaced by double |
| personal-data | Planned | Personal data in test fixtures |

**Proof for tests.** `plumb prove` is a separate command that runs the project's tests twice in temporary worktrees, with the change and without it, and tells whether a new test really fails without the fix. Unlike the rules it executes code of the project, so it belongs in an environment without secrets. The command to run is taken from the base branch, never from the change.

**Policy.** A plumb.toml in the repository root lists protected areas, each with a path pattern, a named owner, an optional reason and a severity. Unknown keys are rejected so that a typo cannot silently disable a rule. A waiver accepts a finding until a given day, with a reason and a named owner; the finding stays in every report, and a change cannot waive its own findings.

**Output.** A human-readable report, or JSON with --format json. Exit code 0 means clean, 1 means findings at or above the chosen severity, 2 means a tool error.

**Evidence record.** With --evidence, Plumb writes a JSON file containing the tool version, a timestamp, the base, merge-base and head commits, the policy source and its SHA-256, a severity summary and every finding. The record is not yet signed or tamper-evident; signing is on the roadmap.

**Integration.** In CI, check out full history so the merge-base can be found, run plumb check, and publish the evidence file as a pipeline artifact. A hook mode for coding agents is planned.

## 5. UK regulatory context

The FCA has said it will not write AI-specific rules. It applies the Consumer Duty, SYSC and the Senior Managers and Certification Regime (SM&CR), together with operational resilience and outsourcing rules, to AI in the same way as to other activity. On 19 October 2026 it published examples of good and poor practice that extend this to agentic AI. Law-firm commentary on that publication stresses three points:

- a named senior manager remains accountable for the business area in which AI operates;
- technical ownership of an AI system does not replace accountability in the business area responsible for its outcomes;
- firms should be ready to evidence their AI inventory, governance approvals and allocation of accountability to supervisors.

How Plumb’s controls line up with that:

| Plumb capability | Control it supports |
|---|---|
| protected-path with a named owner | Clear ownership of each business area, and a visible point of escalation |
| Policy read from the merge-base; policy file flagged | Change control: a change cannot weaken the rules that govern it |
| Evidence record | Traceability of what was checked, under which policy, at which commit |
| risky-file and NuGet rules | Supply-chain and third-party risk controls that support operational resilience |

Two caveats. First, the FCA’s focus is AI used in business processes such as underwriting, claims and customer service. AI-assisted software development falls under its rules indirectly, through change management, operational resilience and third-party risk; that reading is ours, not the regulator’s. Second, these are engineering controls. Whether they satisfy a particular firm’s obligations is for its compliance and legal functions to decide. This paper is not legal advice.

## 6. Threat model and limits

- **Not proof of correctness.** A clean run means no rule fired. It says nothing about logic bugs, which still need tests and human review.
- **Enforcement matters.** A check that runs only on a developer’s machine, or in a hook an agent can edit, can be bypassed. Enforce it server-side with branch protection.
- **Evidence is unsigned today.** Anyone with write access to the artifact store could alter a record. Signed attestations are planned.
- **Policy bootstrap.** If the policy file is introduced in the same change, Plumb falls back to the working-tree copy and records the source as worktree in the evidence, so reviewers can see it.
- **Path rules are shallow.** risky-file and protected-path see which files changed, not what changed inside them. The one exception: risky-file warns instead of failing if only versions were changed. The NuGet rules read file contents; content-aware rules for C# are still to come.
- **Needs git history.** Shallow clones break merge-base detection.
- **False positives are the main adoption risk.** Mitigation: warnings when unsure, scoped rules and measured dismissal rates.

## 7. Adoption path for a pilot

1. Run Plumb as a non-blocking CI step on one repository for two weeks and log every finding.
2. With the business owners, define the protected areas and their named owners.
3. Make risky-file errors blocking in CI; keep everything else as warnings.
4. Add the NuGet rules now and the C# rules as they ship, scoped to the sensitive paths.
5. Review the numbers: false-positive rate, time in review, findings per pull request and escaped defects. LeadDev found that only 22% of organisations track escaped defects, against 30% that track AI token usage.
6. Decide whether to extend, tune or stop.

## 8. Roadmap

| Phase | Focus | Size (part-time, one developer) |
|---|---|---|
| 0 | Make it trustworthy: cross-platform tests, binaries | 1–2 weeks |
| 1 | NuGet supply chain: packages, look-alikes, allowed feeds | 2–3 weeks |
| 2 | C# tests and domain rules | 3–4 weeks |
| 3 | Evidence: waivers (done), signing, SARIF | 3–4 weeks |
| 4 | Agent loop: hook mode, fix hints | 2–3 weeks |
| 5 | More rules and ecosystems | Ongoing |

The full plan, exit criteria and risks are in ROADMAP.md in the repository.

## 9. Open questions

- Which evidence format and retention period would your audit and compliance functions accept?
- Who is the named owner for each protected area?
- Which paths contain calculation logic where domain rules would earn their keep?
- Does your employer’s IP policy allow this tool to be developed and published outside the company?

## References

- JetBrains State of Developer Ecosystem 2026, via SD Times: https://sdtimes.com/softwaredev/state-of-developer-ecosystem-report-2026/
- LeadDev AI Code Review Report 2026 (sponsored by CodeRabbit), press release: https://www.businesswire.com/news/home/20261123770813/en/
- VentureBeat coverage of the LeadDev report: https://venturebeat.com/ai/nearly-half-of-surveyed-engineers-and-leaders-say-the-ai-agents-that-write-their-code-also-review-it
- SD Times coverage (CodeRabbit growth, escaped-defect tracking): https://sdtimes.com/coderabbit-survey-finds-most-engineers-dont-fully-understand-the-ai-generated-code-they-approve/
- Stack Overflow Developer Survey 2026: https://survey.stackoverflow.co/2026
- Cloud Security Alliance, AI package registry systemic risk (June 2026): https://labs.cloudsecurityalliance.org/wp-content/uploads/2026/06/CSA_research_note_ai-package-registry-systemic-risk_20260623-csa-styled.pdf
- Cloud Security Alliance, Mini Shai-Hulud (May 2026): https://labs.cloudsecurityalliance.org/research/csa-research-note-shai-hulud-supply-chain-ai-pipeline-202605/
- The Hacker News, NuGet coverage: https://thehackernews.com/search/label/NuGet?hl=en_US
- Dark Reading, attacks on .NET developers (Socket guidance): https://www.darkreading.com/threat-intelligence/attackers-net-developers-poisoned-job-assessments
- Insurance Business, FCA agentic AI expectations: https://insurancebusinessmag.com/uk/news/technology/fca-sets-out-accountability-expectations-for-agentic-ai-in-financial-services-598548.aspx
- PwC, FCA sets out responsible AI practice: https://www.pwc.co.uk/industries/financial-services/understanding-regulatory-developments/fca-sets-out-responsible-ai-practice.html
- Addleshaw Goddard, FCA paper on AI in financial services: https://www.addleshawgoddard.com/en/insights/insights-briefings/2026/financial-services/fca-paper-ai-financial-services-good-practice-areas-improvement/
- Ropes & Gray, FCA expectations on AI governance: https://www.ropesgray.com/en/insights/viewpoints/102n7e3/from-principles-to-practice-the-fcas-evolving-expectations-on-ai-governance
- Assay CLI README: https://docs.rs/crate/assay-cli/3.1.0/source/README.md
- Docker, A New Approach for Coding Agent Safety: https://www.docker.com/?p=83334
- Aikido Endpoint launch: https://www.globenewswire.com/news-release/2026/04/20/3276846/0/en/Aikido-Security-Launches-Endpoint-Protection-for-Developer-Devices-as-Software-Supply-Chain-Attacks-Hit-Unprecedented-Scale.html
