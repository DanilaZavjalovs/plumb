# plumb

**AI agents write code faster than people can review it.** Among hundreds of good
lines one is easy to miss: the test that was skipped to get a green build, the
package that is not the one you know, the migration that was edited after it had
run, the workflow that can now write to your repository.

`plumb` finds these changes. This branch was meant to fix how a price is rounded:

```
$ plumb check
error[risky-file] .github/workflows/ci.yml  #e366fe0b
    file modified: CI workflows run with repository secrets and permissions
error[migration-edited] src/Migrations/20260114093000_AddOrders.cs  #8b9150d0
    migration `20260114093000_AddOrders` is already in the base branch, but was edited: EF Core goes by the ID, so a database that already has it will not get this change. Create a new migration instead
error[weakened-test] tests/PriceTests.cs:5  #bd49df35
    test `PriceTests.Rounds_half_up` is now skipped: `Skip` in `[Fact]` was added
warning[nuget-package] src/Shop.csproj:4  #c8403707
    new package `Newtonsoft.Jsonn` 13.0.3 looks like the popular package `Newtonsoft.Json` (one letter apart): check on nuget.org that it is the one you mean, or add it to [nuget] allow

3 error(s), 1 warning(s), 0 info
```

One program. No LLM, no network, nothing leaves your machine. Every finding comes
from a [rule you can read](#rules), and the same change always gives the same
answer. `plumb check` only reads. It runs no code of your project, and no command
that is set in the configuration of git, such as a filter or a hook.

## Install

> There is no release yet. Until the first one is published, build plumb yourself:
> `cargo install --locked --git https://github.com/DanilaZavjalovs/plumb`. This
> needs Rust, a C compiler and some minutes.

**Linux and macOS**

```sh
# or aarch64-unknown-linux-musl, aarch64-apple-darwin (Apple silicon), x86_64-apple-darwin
file=plumb-x86_64-unknown-linux-musl.tar.gz
url=https://github.com/DanilaZavjalovs/plumb/releases/latest/download
curl -fsSLO "$url/$file" -O "$url/SHA256SUMS"
sha256sum --check --ignore-missing SHA256SUMS   # on macOS: shasum -a 256 instead of sha256sum
tar -xzf "$file" plumb
sudo mv plumb /usr/local/bin/
```

**Windows** (PowerShell)

```powershell
$file = "plumb-x86_64-pc-windows-msvc.zip"
$url = "https://github.com/DanilaZavjalovs/plumb/releases/latest/download"
Invoke-WebRequest "$url/$file" -OutFile $file
Invoke-WebRequest "$url/SHA256SUMS" -OutFile SHA256SUMS
if (-not (Select-String -Quiet "$((Get-FileHash $file).Hash)  $file" SHA256SUMS)) { throw "wrong SHA-256" }
Expand-Archive $file "$HOME\plumb"
# Then add the folder plumb in your home directory to PATH.
```

plumb needs `git`, and nothing else.

## Start

1. **Look at a change.** Run `plumb check` in a git repository. It compares your
   working tree, with everything that is not committed yet, with the default
   branch. Another one: `plumb check --base develop`.
2. **Check every pull request.** Add [one small workflow](#github-actions). The
   findings are in one comment that is kept up to date.
3. **Let your agent see it first.** Add [the hook for Claude Code](#claude-code):
   Claude fixes what it did by mistake before you see it.
4. **Say what matters to you.** `plumb init` creates a `plumb.toml` for
   [areas with an owner](#policy), approved packages, and
   [waivers](#waivers) for findings that are fine.

Not every error is a mistake. The workflow may have to change, and then plumb says
only that somebody should look. Errors give the exit code 1, warnings do not.

A second command, [`plumb prove`](#plumb-prove-does-the-new-test-catch-the-bug),
runs your tests with and without the change and tells whether a new test really
catches the bug.

> **Status: pre-alpha.** Names of rules, fields of the output and the format of the
> policy may still change. What comes next is in [ROADMAP.md](ROADMAP.md).

## Options

| Option | Default | Meaning |
|---|---|---|
| `--base <ref>` | default branch | Ref to compare against: `origin/HEAD` if known, else `main`, `master`, `origin/main`, `origin/master` |
| `--format human\|json\|markdown` | `human` | Output format. `markdown` is a short summary for a pull request, with the errors first |
| `--fail-on info\|warning\|error` | `error` | Lowest severity that fails the run |
| `--policy <file>` | `plumb.toml` at the merge-base | Use this policy file instead |
| `--evidence <file>` | none | Also write the JSON evidence report |
| `--record` | off | Append this run to the local run log (also on with `PLUMB_RECORD=1`); see [Improving plumb with your own data](#improving-plumb-with-your-own-data) |
| `--data-dir <dir>` | `plumb` inside the git directory | Where the run log and labels live |

Other commands: `plumb init` (see [Policy](#policy)), `plumb prove` (see
[below](#plumb-prove-does-the-new-test-catch-the-bug)),
`plumb label <id>... --as useful|noise|expected` and
`plumb stats [--format human|json] [--include-names]`.

Exit codes of `plumb check`: `0` clean, `1` findings at or above `--fail-on` that
are not [waived](#waivers), `2` tool error.

## Policy

plumb works without a policy. To add one, run `plumb init`: it creates a
`plumb.toml` in the repository root in which everything is explained and switched
off. An existing file is never changed.

```toml
[[protected]]
path = "src/Pricing/**"
owner = "Head of Pricing"
reason = "Rating engine: changes affect customer premiums"
severity = "error"   # info | warning (default) | error
```

- `path` is a glob, matched against the path from the repository root without
  regard to case. `*` also matches `/`: `src/*` covers `src/a.cs` and
  `src/deep/er/b.cs`, the same as `src/**`. There is no pattern for "this
  directory only".
- The policy is read from the **merge-base commit**, so a change cannot weaken
  the policy it is being checked against.
- `plumb.toml` is itself flagged as a risky file whenever it changes.
- Unknown keys are rejected: a typo must fail loudly, not disable a rule. If a
  change breaks `plumb.toml`, the error `policy.invalid` says so before it reaches
  the base branch, where every run would end with exit code 2.
- A policy that does not exist at the merge-base (first adoption) is read
  from the working tree; `policy.source` in the evidence says which was used.

```toml
[nuget]
allow = ["Contoso.Internal.Pricing"]   # approved: info instead of warning
block = ["Some.Banned.Package"]        # error whenever added or changed
watch = ["Contoso.Internal.Claims"]    # your own IDs: imitations of them are reported
allowed_sources = ["https://api.nuget.org/v3/index.json"]  # any other new source is an error
```

`[migrations]` is described under [`migration-edited`](#migration-edited-in-detail).

### Waivers

A finding can be right and still be fine. A waiver says who accepted it, why, and
until when:

```toml
[[waiver]]
rule = "weakened-test.skipped"   # a rule, or one `code` of a rule
path = "tests/Legacy/**"         # a glob, as in [[protected]]
reason = "Waits for the test database, ticket 123"
owner = "Jane Doe"
until = 2027-03-31               # the last day, in UTC

[[waiver]]
id = "e366fe0b"                  # instead of rule and path: one finding
reason = "The new deploy job was reviewed"
owner = "Jane Doe"
until = 2027-01-31
```

`reason`, `owner` and `until` are required. `rule` and `code` of each finding are
in the JSON report.

| Situation | What plumb does |
|---|---|
| the waiver is in the base branch and has not ended | the finding stays in every report with owner, reason and date, but does not count for the exit code |
| it has ended | the finding counts again, and its message says when the waiver ended |
| it was added or changed by this change | it is not applied; the warning `waiver.added` shows it to the reviewer |
| there is no `plumb.toml` at the merge-base yet | the same: waivers never apply to the change that brings them |
| a field is missing, the rule is unknown, or the date does not exist | exit code 2 |

Know this before you use one:

- **An `id` stands for the code, the file and the subject, not for the content.**
  A waiver for a change of `ci.yml` also covers the next change of `ci.yml`, until
  it ends. Keep the time short.
- Changes of `plumb.toml` itself cannot be waived. A pull request that adds a
  waiver is therefore always red, because it is the one place where the checks can
  be weakened. If plumb is a required check, somebody who may bypass it has to
  merge that pull request.
- An open pull request gets a new waiver when its CI runs again. On your own
  machine, merge the base branch first.
- The result depends on the day of the run, which the evidence report records.
  Everything else in plumb depends only on the change.
- Waivers in a file that you name with `--policy` do apply. Do not point it at a
  file that the change can edit.

## Evidence

`--evidence plumb-evidence.json` writes a record you can keep as a CI artifact
(only the first of the four findings above is shown here):

```json
{
  "version": 1,
  "tool": { "name": "plumb", "version": "0.1.0" },
  "generated_at_unix": 1796000000,
  "git": { "base": "main", "merge_base": "9f2c...", "head": "4be1..." },
  "policy": { "source": "base", "sha256": "..." },
  "summary": { "errors": 3, "warnings": 1, "info": 0, "waived": 0 },
  "findings": [
    { "id": "e366fe0b787b", "rule": "risky-file", "code": "risky-file",
      "severity": "error", "file": ".github/workflows/ci.yml", "line": null,
      "subject": ".github/workflows/", "message": "...", "waiver": null }
  ]
}
```

`policy.source` is `explicit`, `base`, `worktree` or `none`. The record is not
signed yet (see the roadmap).

## Rules

| Rule | Status | What it catches |
|---|---|---|
| `risky-file` | shipped | Changes to agent config (`.claude/`, `.codex/`, `.gemini/`, `.mcp.json`, `.cursor/`, `.windsurf/`) and agent instructions (`AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md`), editor config (`.vscode/tasks.json` and `settings.json`, `.devcontainer/`), CI (GitHub workflows and local actions, GitLab CI, Azure Pipelines, Jenkinsfile), `CODEOWNERS`, package config (`.npmrc`, `.yarnrc.yml`, `.pnpmfile.cjs`, `nuget.config`), MSBuild (`Directory.Build.props/targets/rsp`), `.config/dotnet-tools.json`, `global.json`, `Directory.Packages.props`, git hooks (`.husky/`, `.githooks/`), `.gitmodules`, and `plumb.toml` |
| `protected-path` | shipped | Changes under paths the policy assigns to a named owner |
| `nuget-package` | shipped | New or changed NuGet packages in `.csproj`, `.fsproj`, `.vbproj`, `.sqlproj`, `.proj`, their `.user` files, `.props`, `.targets`: blocked, non-ASCII and look-alike names, floating versions, downgrades |
| `nuget-source` | shipped | New package sources in `nuget.config`: not in `allowed_sources`, plain `http://`, local folders, cleartext passwords |
| `migration-edited` | shipped | Database migrations (EF Core, Flyway, Prisma, or named by the policy) that are already in the base branch and were edited, deleted or renamed |
| `nested-repo` | shipped | Folders that are git repositories of their own (clones, worktrees, submodules): plumb says that it did not check them |
| `weakened-test` | shipped | C# tests (xUnit, NUnit, MSTest) that were skipped or removed, that lost assertions, or whose assertions cannot fail any more |
| `policy-change` | shipped | A change of `plumb.toml` that adds or changes a [waiver](#waivers), or after which plumb cannot read it |
| `money-type`, `time-handling`, `rounding` | planned | Domain invariants in configured paths |
| `personal-data` | planned | Personal data in test fixtures |

### Changes that git does not show

Some changes never appear in `git status` or in a review. plumb looks for them:

| Situation | What plumb does |
|---|---|
| a `risky-file` is ignored, and the ignore rule was added by this change | warning |
| a `risky-file` is ignored by an older or a personal rule | info: it may have been there for months, and plumb cannot tell |
| a file is marked `assume-unchanged` or `skip-worktree` and differs from what git has | every rule checks it like any other change, and the message names the mark |
| a sparse checkout leaves a changed file out of the working tree | the version in the index is checked |
| `core.fsmonitor` names a command that tells git which files have changed | the command is not run, and git compares every file itself |
| `.gitattributes` gives a file a filter (`filter.*.clean` or `filter.*.process`), which could tell git that nothing has changed | the filter is not run, also not in a nested repository. The file is compared as it is on disk, even if git has already noted it as unchanged, and the message names the filter |
| a file is in Git LFS | its size and SHA-256 are compared with the pointer that git has, without running Git LFS |
| a new folder is a git repository of its own, or a submodule has changed, even with `ignore = all` in `.gitmodules` | warning: what is in it was not checked |
| an ignored folder is a git repository of its own | info: what is in it was not checked |

An ignored directory such as `node_modules/`, `bin/` or `obj/` is not searched,
and other ignored files are not reported. Your index is never modified, and no
hook of git runs.

Limits you should know about:

- Like git, plumb takes a file for unchanged if it has the size and the time that
  the index has for it. Only files with a filter are read all the same. Whoever
  can write to `.git` can make the index wrong, so for a change that you do not
  trust run plumb on a fresh clone, as in CI.
- Files of Git LFS are large. If git has noted one as unchanged and its size is
  the one in the pointer, it is not read again.
- plumb cannot switch off a filter with `=` in its name. The run then ends with
  exit code 2.
- A mark such as `assume-unchanged` is not looked for in a nested repository.

### `risky-file` in detail

A change of a risky file is an error. It is a warning for agent instructions
(`AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md`), `.cursor/`,
`.windsurf/`, `.vscode/settings.json`, `.devcontainer/`, `.yarnrc.yml`,
`global.json`, git hooks and `.gitmodules`, and info for
`Directory.Packages.props`.

If only versions were changed in one of these files, as a bot does it, the error
becomes the warning `risky-file.version-only`:

| File | May change |
|---|---|
| workflows and local actions | the reference of an action: a commit to another commit, a version to another version, anything to a commit. The comment behind it may only get another version |
| `.config/dotnet-tools.json` | `version` of a tool |
| `Directory.Build.props`, `Directory.Build.targets` | versions of packages, and of the project itself (`Version`, `VersionPrefix`, `VersionSuffix` and the like) |

The rest of the file has to be the same. It stays an error if

- it is another action or another owner,
- a commit becomes a tag or a branch, or a version becomes a branch: these can
  be moved to other code,
- the new version is lower than the old one,
- the new version is not plainly a version, such as `1.*` or `$(Foo)`,
- anything else was changed, or plumb is not sure.

**plumb does not check whom a commit belongs to.** It has no network, and GitHub
also runs `actions/checkout@<commit>` if the commit is from a fork of that
repository. The comment behind it can name any version. The message says so each
time. If you want to approve these changes one by one, use `--fail-on warning`.

How much this matters: we ran plumb on the last 200 changes of the default branch
of four projects (January 2027). Without this distinction 208 of these 800
changes were red (26.0%), with it 52 are (6.5%):

| Red changes of 200 | without | with |
|---|---|---|
| Polly | 113 | 6 |
| NUnit | 34 | 17 |
| Bitwarden server | 29 | 15 |
| FluentValidation | 32 | 14 |

### `nuget-package` in detail

Compares package items (`PackageReference`, `PackageVersion`,
`GlobalPackageReference`, `PackageDownload`) in every changed project or
MSBuild file with the same file at the merge-base commit. Lists
(`Include="A;B"`) are split, escapes are decoded as MSBuild does (`%45vil.Pkg`
is `Evil.Pkg`, and `A%3BB` is one name), and `VersionOverride` wins over
`Version`.

| Situation | Severity |
|---|---|
| package is in `[nuget] block` | error |
| package ID contains non-ASCII characters (homoglyphs) | error |
| new package that looks like a popular one (`Newtonsoft.Jsonn`) | warning |
| new package that no project in the repository used at the base | warning |
| new item whose name MSBuild computes (`$(Foo)`, `@(Foo)`), unless this text is in `[nuget] allow` | warning: the name could not be determined |
| floating version (`1.*`) | warning |
| version downgrade | warning |
| new package that is in `[nuget] allow` or already used elsewhere | info |
| version upgrade or other version change | info |

Limits you should know about:

- The look-alike list (`data/popular-nuget.txt`) is hand-curated, not a
  download ranking. Edit it and rebuild.
- Families of names that differ by one letter (for example `AWSSDK.SQS` and
  `AWSSDK.SNS`) can trigger false look-alike warnings; add them to `allow`.
- Names and versions from MSBuild properties (`$(Foo)`) are compared as text,
  not resolved. If only the property changes, nothing is reported.
- Removed packages are not reported.
- MSBuild reads `App.csproj.user` together with `App.csproj`, so plumb checks it
  too. But git often ignores these files. Packages in an ignored file are not
  reported, although they are part of the build on this computer.
- UTF-8 and UTF-16 files are read; UTF-16 needs a byte order mark, as in
  MSBuild itself.
- A changed project whose file name is not valid UTF-8 cannot be read. The
  run then ends with exit code 2 instead of passing the file as clean.
- Known vulnerabilities are out of scope: use `dotnet list package --vulnerable`.
- `Directory.Packages.props` is reported by `risky-file` as info only, because
  this rule gives the per-package detail.

### `migration-edited` in detail

A migration tool keeps a record in each database of what has run there. If a
migration is edited after that, the tool does not run it again, or it stops
with a checksum error, and the databases drift apart. The rule reports changes
to migrations that exist at the merge-base commit. A new migration is never
reported, however often it is edited in the branch.

plumb cannot know whether a migration has already run anywhere. The message
only says that it is in the base branch.

| Tool | Recognized by | The tool goes by |
|---|---|---|
| EF Core | `<14 digits>_<Name>.cs` with `[Migration("...")]` in it or in the `.Designer.cs` next to it | the ID in the attribute |
| Flyway | `V<version>__*.sql` below `db/migration/` | the file name |
| Prisma | `*/migration.sql` with `migration_lock.toml` in the folder above | the folder name |
| any other | `[migrations] paths` in the policy | the path |

| Situation | Severity |
|---|---|
| edited | error |
| deleted | error; several in one folder, as in a squash, are one finding |
| EF Core: the ID was changed or removed | error |
| moved or renamed, and what the tool goes by has changed | error |
| moved or renamed, but what the tool goes by is the same | info |
| only whitespace, line endings or the encoding were changed | warning |
| EF Core: only `using` directives or comments were changed | warning |
| EF Core: only the generated `.Designer.cs` was edited or deleted | warning |

Never reported: `*ModelSnapshot.cs` (EF Core changes it with every migration),
repeatable Flyway migrations (`R__*.sql`) and `migration_lock.toml`.

```toml
[migrations]
paths = ["db/changes/**/*.sql"]   # in addition to what plumb recognizes
exclude = ["legacy/**"]           # files this rule does not look at
```

Limits you should know about:

- Migrations of EF6 and FluentMigrator, and Flyway migrations outside of
  `db/migration/` or with another prefix, are only checked if `paths` names them.
- A changed `namespace` counts as an edit, although EF Core does not care about
  it. For Flyway and Prisma a changed comment is an edit too, because it changes
  the checksum.
- A Flyway or Prisma migration that was moved and edited at the same time is
  reported as deleted.

### `weakened-test` in detail

There are two ways to a green build: fix the code, or weaken the test. The rule
looks up each test of the merge-base commit in the working copy, also in other
changed files and under another name, and compares the two. New tests are never
reported, however little they check.

It reads the syntax of C# and knows no types. Tests are recognized by the names
of their attributes in xUnit, NUnit and MSTest, and by names that end in `Fact`,
`Theory` or `TestMethod`. Assertions are recognized by name too: the `Assert`
classes, FluentAssertions, Shouldly, the checks of Moq, NSubstitute and
FakeItEasy, and methods that are named like one, such as `VerifyTotal()`.
Assertions in methods of the same file count for the test that calls them.

| `code` | Situation | Severity |
|---|---|---|
| `weakened-test.skipped` | a test, a class, a row of data or a whole project is now skipped: `Skip`, `[Ignore]`, `[Explicit]`, or `Assert.Ignore()`, `Assert.Inconclusive()`, `Assert.Skip()` and `Assert.Pass()` where the test always reaches them | error |
| `weakened-test.skipped-conditionally` | it can now be skipped: in an `if` or `#if`, with `SkipWhen`, `[Platform]` or `Until`, or the reason is a constant from elsewhere | warning |
| `weakened-test.always-true` | fewer assertions than before, and a new one that cannot fail: `Assert.True(true)`, `Assert.Equal(1, 1)`. Warning if it only compares something with itself | error |
| `weakened-test.no-assertions` | no assertion is left. Info if the test now calls something that plumb does not know | warning |
| `weakened-test.fewer-assertions` | some are left | info |
| `weakened-test.removed` | a test was deleted or commented out, or is not marked as a test any more. Info if it used something that this change also removes from the code | warning |
| `weakened-test.unparsed` | a file was not checked, or not all of it | warning |

Removed tests and lost assertions are one finding for each file, with the names
of the tests in it.

Not reported: tests that were moved, renamed or split; assertions that were
moved into a method or another test, or rewritten with another library; tests
that became rows of a `[Theory]` or `[TestCase]` with much the same body; and
whatever happens to a test that was skipped before. If plumb cannot tell whether
a test was merged, rewritten or dropped, it is a warning that says so.

A test with a new name is the same one if three quarters of it are the same. Half
is enough if the new test is at the same place, between the same two tests, and
the old one used something that this change removes from the code: then a
property was renamed, and its test with it.

Known mistakes. These tests are weaker, and plumb does not see it:

- a strong assertion became a weak one: `Assert.Equal(3, x)` is now
  `Assert.NotNull(x)`, or an expected value was changed;
- the test is not built any more: `<Compile Remove="...">` in a project file,
  or `#if` around the whole test;
- the assertions are not reached any more: an early `return`, `if (false)`, an
  exception that is caught and ignored;
- rows of data were removed from a test that still has others;
- the test is skipped in `[SetUp]`, in a constructor or in a method that it
  calls, its class has lost `[TestClass]`, or `[Ignore]` is on a part of a
  `partial` class in another file;
- assertions were removed from a helper in another file;
- the attribute of the tests has a name of its own, such as `[Scenario]`.

And these are fine, and plumb reports them anyway:

- a test was removed for a good reason that is not in the code, for example
  because another test covers the same. That is the most common case;
- a test was rewritten and renamed at the same time, so that less than three
  quarters of it are the same. If it is still at the same place and half of it is
  the same, the warning names the new test;
- several assertions became one that checks as much, such as
  `BeEquivalentTo()` (info).

All branches of `#if` are read as if they were there together. Some do not fit,
for example two versions of the start of a method. Of these only the first
branch is read. If another one has changed and could have something to do with
tests, the finding `weakened-test.unparsed` says so.

How often it speaks up, measured on the last 600 C# commits each of Polly,
Newtonsoft.Json and MQTTnet and the last 367 of Serilog, of which 1,227 change
tests: an error in 4 (0.3%), each for a test that was really skipped, at most a
warning in 56 (4.6%), all about removed tests, and only info in 75 (6.1%).

### `nuget-source` in detail

Compares the `nuget.config` in the working tree with the one at the merge-base
commit and reports each *new* package source:

| Situation | Severity |
|---|---|
| source is in `[nuget] allowed_sources` | info; the message still says when it is plain `http://` |
| `allowed_sources` is set and the source is not in it | error |
| plain `http://` (other than localhost) | error |
| local or network folder | warning |
| any other new source | warning |
| new `ClearTextPassword` (not a `%ENV_VAR%` placeholder) | error |

The password is never copied into messages, evidence or the run log, and
`user:password@` in a source URL is masked. Not covered yet:
`packageSourceMapping`, removed sources, and sources inherited from a parent
`nuget.config`. `risky-file` still flags every `nuget.config` change as an
error; this rule explains why.

## `plumb prove`: does the new test catch the bug?

An agent fixes a bug and adds a test. Would that test have failed before the
fix? `plumb prove` runs the tests twice, each time in a clean temporary git
worktree:

1. with the whole change, committed or not;
2. with the new tests, but everything else as it is at the merge-base commit.

```
$ plumb prove --base main
plumb: running the tests with the change ...
plumb: running the tests without the change ...
plumb: proven: 1 of 2 new or changed tests fail without the change
  Shop.Tests.PriceTests.Rounds  (tests/PriceTests.cs)
    with the change: passed, without it: failed
  Shop.Tests.PriceTests.Zero  (tests/PriceTests.cs)
    with the change: passed, without it: passed
note: 1 new or changed test(s) also pass without the change
```

| New and changed tests without the change | with the change | Verdict |
|---|---|---|
| at least one fails | all pass | `proven` |
| all pass | all pass | `not-proven` |
| no report (build error, timeout, crash), or the test is not in it | any | `inconclusive` |
| any | one fails or is skipped | `inconclusive` |

If no test was added or changed, or nothing else was, there is nothing to
prove and nothing is run.

### This runs code

> `plumb check` only reads. `plumb prove` builds the project and runs its tests,
> and that includes the code in the change. **For a pull request from somebody
> you do not trust, run it only in an isolated environment without secrets.**

The change cannot choose the command: it comes from `plumb.toml` at the
merge-base commit, or from your command line. A `[prove]` section that exists
only in the working copy is not used, and the run ends with exit code 2.

Your files, your index and your branches are not touched, and git hooks do not
run. Filters of git do, because the tests may need the files of Git LFS. The
worktrees are in the system's temporary folder. They are removed at the
end, also after a timeout or Ctrl+C, and all processes that the tests have
started are stopped. If plumb itself is killed, delete the folder
`plumb-prove-*` there and run `git worktree prune`.

### Settings

```toml
[prove]
command = ["dotnet", "test", "--disable-build-servers", "--logger", "trx", "--results-directory", "{results}"]
tests = ["tests/**"]     # what belongs to the tests, with their data and project files
setup = []               # optional, runs before the tests, for example ["npm", "ci"]
timeout_minutes = 15     # for each of the two runs
```

Commands are lists of arguments and run without a shell in the root of the
worktree. `{results}` is an empty folder; the tests must write TRX or JUnit XML
reports there, because an exit code does not tell a failed test from a failed
build. Other commands that do this:

- pytest: `["pytest", "--junitxml={results}/junit.xml"]`
- vitest: `["npx", "vitest", "run", "--reporter=junit", "--outputFile={results}/junit.xml"]`

Without a policy: `plumb prove --tests "tests/**" -- dotnet test --logger trx --results-directory {results}`

| Option | Default | Meaning |
|---|---|---|
| `--base <ref>` | default branch | As for `plumb check` |
| `--tests <glob>` | from the policy | Files that belong to the tests; can be repeated |
| `--timeout-minutes <n>` | from the policy, else 15 | Time for each run |
| `--format human\|json` | `human` | Output format |
| `--evidence <file>` | none | Also write the JSON report |
| `--require-proven` | off | Exit code 1 for `not-proven`, 2 for `inconclusive` |
| `-- <command>` | from the policy | The test command |

Without `--require-proven` the exit code is `0` for every verdict; `2` is a tool
error. The JSON report has neither the command line nor any output of the tests,
because both can hold secrets. If a run gives no result, the last lines of its
output are shown in the terminal.

### What the verdict does not say

- **A refactoring**, or a test for behaviour that was right before, gives
  `not-proven`. That is expected.
- **A new function.** In a compiled language a test that calls it cannot be built
  without the change. That is `inconclusive` for all tests in the same project.
  In Python or JavaScript such a test always fails without the change, so
  `proven` says little.
- **An unstable test** can fail in the second run by chance, which gives a false
  `proven`. Each test runs only once.
- **Data outside of `tests`.** If a new test needs a new file that no glob in
  `tests` covers, it fails without the change because the file is missing. The
  same goes for a new package version in `Directory.Packages.props`.
- **Ignored files** such as `.env` or `node_modules` are not in the worktrees.
  Create them with `setup`. The content of submodules is missing too.
- **Which tests are new** is found by looking up class and method names of the
  report in the changed test files. If that does not work, for example for a
  test method that is inherited or has a generated name, the verdict is
  `inconclusive`. Changed test files without a new test in the report are listed.
- `dotnet test` with Microsoft.Testing.Platform needs the package
  `Microsoft.Testing.Extensions.TrxReport` and other options.

## Improving plumb with your own data

False positives decide whether a tool like this survives. plumb can keep a
local log of its runs and your verdicts, and summarise them:

```sh
plumb check --record            # or: export PLUMB_RECORD=1  ($env:PLUMB_RECORD = "1" in PowerShell)
plumb stats                     # terminal view; lists unlabeled findings with ids
plumb label a1b2c3d4 --as noise --note "our own workflow"
plumb stats --format json       # counts only: safe to paste into a chat or ticket
```

`plumb check` prints each finding's id (`#a1b2c3d4`). It is a fingerprint of
the finding's code, file and subject, so the same issue keeps its id across
runs and ignores line numbers. Labels: `useful` (a real problem), `noise`
(a false positive), `expected` (correct but you accept it).

What is stored, and where: two JSON Lines files, `runs.jsonl` and
`labels.jsonl`, in `plumb/` inside the repository's git directory (shared by
worktrees, never part of a change). Nothing is sent anywhere; recording is off
unless you ask for it.

| File | Holds | Never holds |
|---|---|---|
| `runs.jsonl` | time, tool version, base and head, policy source, files changed, duration, exit code, and per finding: id, rule, code, severity, file, subject | messages, file contents, passwords |
| `labels.jsonl` | finding id, your label, optional note | |

`plumb stats --format json` is redacted by default: counts per finding code,
noise rate, timings and dates, with no file paths, package names, URLs or ids.
Add `--include-names` only if you are comfortable sharing them. The
`code` column shows which heuristic produced a finding (for example
`nuget.lookalike-edit` versus `nuget.lookalike-confusable`), so a noisy
heuristic can be tuned or switched off on evidence rather than a hunch.

## Use in CI

### GitHub Actions

`.github/workflows/plumb.yml`:

```yaml
name: plumb
on: pull_request

permissions:
  contents: read
  pull-requests: write   # for the comment

concurrency:
  group: plumb-${{ github.ref }}
  cancel-in-progress: true

jobs:
  plumb:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
        with:
          fetch-depth: 0   # plumb needs the history
      - uses: DanilaZavjalovs/plumb@v0.1.0
```

The action downloads the release of plumb with the same version, compares it with
the `SHA256SUMS` of the release, and runs `plumb check` against the base branch of
the pull request. An error fails the job. If plumb could not do its work, the job
fails too and says that the change was not checked.

The findings are in the summary of the job and in **one** comment, which every run
updates. A pull request without findings gets no comment.

| Input | Default | Meaning |
|---|---|---|
| `base` | base branch of the pull request | Ref to compare against. Other events need it |
| `fail-on` | `error` | Lowest severity that fails the job: `info`, `warning` or `error` |
| `comment` | `true` | `false` for only the summary. Then `pull-requests: write` is not needed |

The output `report` is the path of the [JSON report](#evidence), for example for
`actions/upload-artifact`. Give the step an `id` and the upload `if: always()`.

- **Pull requests from forks** and from Dependabot get a token that can only
  read. Their findings are in the summary of the job.
- **Do not use `pull_request_target`.** Its token can write, also for a pull
  request from a stranger, and its checkout is not the change. The action refuses
  to run there.
- A tag can be moved. To be sure of what runs, write the commit SHA of the release
  instead of `v0.1.0`.
- The action runs on Linux, macOS and Windows. The comment needs the GitHub CLI,
  which the runners of GitHub have.
- The pull request that adds this workflow is red, because plumb reports every
  change of a workflow.
- A pull request can also change the workflow that checks it. Let `CODEOWNERS`
  require a review for `.github/`, as for every other check.

### Other CI systems

Download plumb, compare the SHA-256, and run it. For example in Azure Pipelines:

```yaml
steps:
  - checkout: self
    fetchDepth: 0
  - script: |
      set -e
      cd "$(Agent.TempDirectory)"
      url=https://github.com/DanilaZavjalovs/plumb/releases/download/v0.1.0
      file=plumb-x86_64-unknown-linux-musl.tar.gz
      curl -fsSLO "$url/$file" -O "$url/SHA256SUMS"
      sha256sum --check --ignore-missing SHA256SUMS
      tar -xzf "$file" plumb
    displayName: Install plumb
  - script: $(Agent.TempDirectory)/plumb check --base origin/main --evidence $(Build.ArtifactStagingDirectory)/plumb-evidence.json
  - task: PublishPipelineArtifact@1
    condition: always()
    inputs:
      targetPath: $(Build.ArtifactStagingDirectory)/plumb-evidence.json
      artifact: plumb-evidence
```

`plumb` needs full history to find the merge-base, and the files in it: do not use
a shallow or a partial clone. In a partial clone (`--filter=blob:none`) git
downloads files when they are needed. plumb switches that off, because it does not
use the network. If something is missing, the run ends with exit code 2 and the
message says how to get it.

To see whether new tests catch the bug, run
`plumb prove --base origin/main` in a job **without secrets**: it runs the code of
the pull request.

## Using it with agents

### Claude Code

With a Stop hook, plumb looks at the change whenever Claude thinks that it is
done. If there is an error, Claude gets the findings and goes on working.

1. Install plumb, so that `plumb --version` works in a terminal.
2. Copy [`plumb.sh`](examples/claude-code/plumb.sh) to `.claude/hooks/plumb.sh`.
3. Copy [`settings.json`](examples/claude-code/settings.json) to
   `.claude/settings.json`. If you have this file already, add the part `Stop` to
   its `hooks`.

| plumb | What happens |
|---|---|
| no errors | Claude stops as usual |
| errors | Claude goes on, once. If there are still errors when it is done again, it stops and you get a message |
| could not do its work, or is not installed | Claude stops, and you get a notice that the change was not checked |

Do not run `plumb check` as a hook without the script: for Claude Code exit code 1
is only a notice and exit code 2 sends Claude back to work, but for plumb 1 means
findings and 2 means that it failed.

plumb compares with the default branch. If Claude works on that branch itself,
only changes that are not committed yet are checked. On Windows the hook needs
Git Bash, which is a part of Git for Windows.

The hook is there to help the agent, not to stop it: whoever can edit
`.claude/settings.json` can remove it. plumb reports such an edit, so let it run in
CI as well.

### Other agents

`plumb check --format json` and the exit code are all an agent needs. Look up what
exit codes mean to your agent before you write a hook.

## What plumb is not

- **Not an LLM reviewer.** It does not judge design or logic.
- **Not a vulnerability scanner.** Use your package manager's audit tooling for known CVEs.
- **Not a sandbox.** It inspects changes; it does not contain a running agent.
- **Not proof of correctness.** A clean run means no rule fired.
- **Not a compliance certificate.** It provides controls and evidence for your own process.

## Development

The C# grammar is C code that is compiled into the binary, so the build needs a
C compiler. Rust already needs most of it for linking: the build tools of Visual
Studio on Windows, the Xcode command line tools on macOS, `gcc` or `clang` on
Linux.

```sh
cargo fmt --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

CI runs the same three commands on Linux, macOS and Windows for every push and
pull request.
CI also runs `action/test.sh`, which tests the scripts of the
GitHub Action with a stand-in for GitHub, and `examples/claude-code/test.sh`. Both
need Bash and the program from `cargo build`.

`tests/e2e.rs` and `tests/prove.rs` run the real binary against temporary git
repositories, so `git` must be on `PATH`. The tests of `plumb prove` bring their
own stand-in for a test runner; .NET is not needed. The three tests that are
shown as ignored are parts of it.

`tests/corpus/weakened-test` has one text file for each change that the rule must
report (`bad`), must not report (`harmless`) or cannot be sure about
(`unclear`), and for the known mistakes above (`missed`). If plumb is wrong
about a change of yours, a new file there is the best bug report.
`tests/corpus.rs` describes the format.

To build, test and capture the complete compiler and test output in one file
(handy for reporting a failure): `./scripts/verify.sh`, or on Windows
`powershell -File scripts\verify.ps1`. Both write `verify-output.txt`.

Add a rule by implementing `Rule` in `src/rules/` and registering it in
`src/rules/mod.rs`. Prefer a warning over an error whenever a rule cannot be
sure.

### Releases

1. Set the new version in `Cargo.toml` and in the examples above (`plumb@v...` and
   the URL for Azure Pipelines), run `cargo build` so that `Cargo.lock` has it too,
   and merge that.
2. Push the tag: `git tag v0.1.0 && git push origin v0.1.0`. It must be the same
   version. `release.yml` runs all tests, builds plumb for the five systems, runs
   the tests again with each of these builds, and creates a **draft** release
   with the archives and `SHA256SUMS`.
3. Look at the draft on GitHub and publish it. The GitHub Action of this version
   works from then on, because it downloads these files. After the first release,
   remove the note in [Install](#install) that there is none.

`SHA256SUMS` comes from the same release as the archives. It finds a damaged
download, but not a release that somebody has replaced. The files are not signed
yet.

## License

MIT, see [LICENSE](LICENSE).

plumb is one program with the libraries in it. Their licences are in the archive
of a release, in `THIRD-PARTY-LICENSES.txt` and, for the standard library of Rust,
in `THIRD-PARTY-LICENSES-RUST.html`. Keep these files with the program when you
pass it on. `scripts/licenses.sh` writes them for each build from the sources of
the libraries, and there is no archive if one of them has no licence.
