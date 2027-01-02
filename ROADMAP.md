# Roadmap

Sizes assume one developer working part-time. They are estimates, not promises.

**Principles:** ship the smallest rule that is right; measure false positives
before adding the next rule; keep one static, offline binary; every finding
needs a reason a reviewer can read.

## Now: v0.1 (pre-alpha)

Done: CLI skeleton, git change collection (including untracked files),
`risky-file`, `protected-path`, `nuget-package`, `nuget-source`, `nested-repo`,
`migration-edited`, `weakened-test`, policy read from the merge-base with waivers
and `plumb init`, evidence report, a Markdown summary, the feedback loop for
tuning (`check --record`, `label`, `stats`), `plumb prove` (do new tests fail
without the change?), a GitHub Action, a hook for Claude Code, and release builds
for Linux, macOS and Windows.

**Verified so far:** CI builds the code and passes all unit and end-to-end
tests on Linux, macOS and Windows. The GitHub Action has only been tested with a
stand-in for GitHub: it needs a published release.

## Phase 0: make it trustworthy (1-2 weeks)

- ~~Build and `cargo test` green on Linux, macOS and Windows; CI for this
  repo~~ done (`.github/workflows/ci.yml`).
- ~~End-to-end tests on temporary git repos~~ done (`tests/e2e.rs`).
- ~~Detect the default branch automatically~~ done (`origin/HEAD`, `main`,
  `master`).
- ~~`git::show` no longer treats every git failure as "file absent"~~ done.
- ~~Changes that git does not show~~ done: ignored risky files,
  `assume-unchanged`, `skip-worktree`, sparse checkouts, filters and
  `core.fsmonitor`, which could tell git that nothing has changed. Nested repositories
  and changed submodules are reported as not checked (`nested-repo`).
- ~~Less noise from `risky-file`~~ done: if only versions were changed in a
  workflow, in `dotnet-tools.json` or in `Directory.Build.props`, it is a
  warning. The README has the numbers from four open projects.
- ~~Exit-code mapping for agent hooks~~ done for Claude Code
  (`examples/claude-code`).
- ~~Release binaries~~ done: a tag builds a draft release for Linux, macOS (x64
  and arm64 each) and Windows.
- **Exit criterion:** one week on a real repository; every false positive logged.

## Phase 1: NuGet supply chain (2-3 weeks)

- ~~`nuget-package`~~ first version written: new and changed
  `PackageReference`, `PackageVersion`, `GlobalPackageReference`,
  `PackageDownload` against the merge-base, with look-alike and non-ASCII detection, floating versions,
  downgrades, and `[nuget] allow` / `block` in the policy.
- ~~`nuget-source`~~ first version written: new sources, `http://`, local
  folders, `allowed_sources`, cleartext passwords. Still missing:
  `packageSourceMapping`, removed sources, inherited parent configs.
- `packages.lock.json` changes.
- MSBuild SDK references (`Project Sdk="Foo.Sdk/1.2.3"`, `global.json`
  `msbuild-sdks`): they are fetched from NuGet and run during evaluation.
- Replace the hand-curated popular-package list with one generated from
  nuget.org data (needs network at build time, not at run time). Until then,
  `[nuget] watch` lets a team add its own IDs without rebuilding.
- Speed: all file versions are read through one `git cat-file --batch`
  process (done). What is left is mostly git itself: `git diff`, and reading
  objects that are not packed yet. The numbers are under "How we will know it
  works".
- Tune the look-alike heuristics on evidence: `plumb stats` splits them into
  `nuget.lookalike-separators`, `-confusable` and `-edit`. If `-edit` shows a
  high noise rate after a week of labeling, restrict or drop it.
- **Exit criterion:** catches look-alike packages in a test corpus; false
  positive rate on the dogfood repo is acceptable to its owners.

## Phase 2: C# tests and domain rules (3-4 weeks)

- ~~tree-sitter-c-sharp integration~~ done.
- ~~`weakened-test`~~ first version written: Skip, Ignore or Explicit added;
  tests or assertions removed; assertions that cannot fail (xUnit, NUnit,
  MSTest). What it does not see is listed in the README. Each situation has its
  own code, so `plumb stats` shows which one is noisy.
- `money-type`: `decimal` replaced by `double` or `float` in configured paths.
- `time-handling`: `DateTime.Now` and time-zone changes in configured paths.
- `rounding`: `Math.Round` and `MidpointRounding` changes in configured paths.
- Domain rules are opt-in per path to keep noise low.

## Phase 3: evidence you can defend (3-4 weeks)

- ~~Waivers: time-boxed, with a reason and a named approver, recorded in the
  evidence~~ done (`[[waiver]]` in the policy).
- Signed evidence (in-toto / DSSE attestation) and a `verify` command.
- ~~A Markdown summary for pull requests~~ done (`--format markdown` and the
  GitHub Action in `action.yml`).
- SARIF output.
- Published JSON Schema; evidence schema v1 frozen.
- Retention and audit guidance, agreed with a compliance function.

## Phase 4: the agent loop (2-3 weeks)

- Hook mode with concise output for agents; examples for more agents than Claude
  Code.
- Fix hints per rule, `plumb explain <rule>`, inline ignore with a mandatory
  reason.
- Evaluate exposing `plumb check` as an MCP tool.

## Phase 5: more rules and ecosystems (ongoing)

- `personal-data`: UK National Insurance numbers, sort code plus account
  number and GB IBANs in fixtures; configurable and low-noise.
- npm: `package.json` scripts, lockfile changes, phantom imports.
- Python (pip, uv).

## Exploring

- Central policy distribution across repositories.
- Findings trends over time.

## Non-goals

LLM-based review, vulnerability databases, sandboxing, auto-fixing code.

## How we will know it works (initial hypotheses, to be tuned)

- Share of findings dismissed as false positives, per rule: under 10%.
- Median run time on a 1,000-file diff: under 1 second. Measured with a
  release build on one Windows 11 machine: 0.9 s for 1,000 changed `.cs`
  files without tests, and 1.4 s for 1,000 test files with ten tests each,
  because those are parsed. For 1,000 changed projects 0.7 s in a packed
  repository, such as a fresh clone, and 1.1 s if no object is packed.
- Share of agent-authored pull requests with an evidence record: 100% in the pilot.
- Time in review and escaped defects, tracked before and after the pilot.

## Risks

- **False positives** end adoption quickly. Mitigation: warnings when unsure,
  scoped rules, dogfooding metrics.
- **Overlap** with LLM reviewers, agent-runtime governance tools and
  supply-chain scanners. Mitigation: stay deterministic and diff-level.
- **Claims.** `plumb` supplies controls and evidence, not compliance.
- **Ownership and naming.** Check employer IP terms and name availability
  (package registries, trademarks) before publishing.

## Feedback loop (done, first version)

- `plumb check --record` (or `PLUMB_RECORD=1`) appends each run to a local log.
- `plumb label <id> --as useful|noise|expected` records verdicts; ids are
  stable fingerprints of code, file and subject.
- `plumb stats` summarises per finding code: occurrences, label counts, noise
  rate, run timings. JSON output has no names unless `--include-names`.

Next for the loop:

- `plumb triage`: walk through unlabeled findings of the last run
  interactively.
- Write a `[[waiver]]` from an `expected` label: a reviewed entry in `plumb.toml`
  (owner, reason, expiry) so it survives in the evidence report.
- Merge logs from several machines or CI (`--data-dir` already allows it for a
  single directory).
