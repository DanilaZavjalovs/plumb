//! `plumb prove`: does a new test fail without the change it came with?
//!
//! An agent fixes a bug and adds a test. If the test passes without the fix
//! as well, it proves nothing. So the tests run twice, each time in a clean
//! temporary worktree: with the whole change, and with everything but the
//! tests as it is at the merge-base commit.
//!
//! Unlike `plumb check` this runs code of the project, and that includes the
//! change. Which command is run comes from the policy at the merge-base
//! commit or from the command line, never from the change.

mod process;
mod results;
mod select;
mod workspace;

use crate::git::{ChangeSet, ChangedFile, Status};
use crate::policy;
use anyhow::{bail, ensure, Result};
use globset::GlobMatcher;
use process::Ended;
use results::{Outcome, Results};
use select::{NewTest, TestFile};
use serde::Serialize;
use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};
use workspace::Workspace;

const RESULTS: &str = "{results}";
const DEFAULT_TIMEOUT_MINUTES: f64 = 15.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Verdict {
    Proven,
    NotProven,
    Inconclusive,
    NothingToProve,
}

impl Verdict {
    fn as_str(self) -> &'static str {
        match self {
            Verdict::Proven => "proven",
            Verdict::NotProven => "not proven",
            Verdict::Inconclusive => "inconclusive",
            Verdict::NothingToProve => "nothing to prove",
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Reason {
    code: &'static str,
    message: String,
}

#[derive(Debug, Serialize)]
pub struct TestReport {
    name: String,
    file: String,
    with_change: Option<Outcome>,
    without_change: Option<Outcome>,
}

/// Tests that are not new. They do not decide, but they can explain.
#[derive(Debug, Default, Serialize)]
pub struct OtherTests {
    fail_with_change: usize,
    fail_only_without_change: usize,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub verdict: Verdict,
    pub reason: Reason,
    /// Where the command comes from: "policy" or "command-line".
    pub command_source: &'static str,
    pub tests: Vec<TestReport>,
    pub other_tests: OtherTests,
    /// Changed files that belong to the tests but have no new or changed
    /// test in the report. They may be helpers, or tests that did not run.
    pub files_without_new_tests: Vec<String>,
    /// Changed git repositories inside this one. The worktrees do not have
    /// what is in them.
    pub nested_repositories: Vec<String>,
}

impl Report {
    fn new(settings: &Settings, verdict: Verdict, reason: Reason) -> Self {
        Report {
            verdict,
            reason,
            command_source: settings.source,
            tests: Vec::new(),
            other_tests: OtherTests::default(),
            files_without_new_tests: Vec::new(),
            nested_repositories: Vec::new(),
        }
    }
}

/// From the command line. What is given there replaces the policy.
#[derive(Debug, Default)]
pub struct Options {
    pub command: Vec<String>,
    pub tests: Vec<String>,
    pub timeout_minutes: Option<f64>,
}

struct Settings {
    command: Vec<String>,
    setup: Vec<String>,
    tests: Vec<GlobMatcher>,
    timeout: Duration,
    source: &'static str,
}

impl Settings {
    fn new(
        options: Options,
        from_base: Option<policy::Prove>,
        changes: &ChangeSet,
    ) -> Result<Self> {
        let in_policy = from_base.unwrap_or_default();
        let missing = |what: &str| {
            let mut text = format!(
                "`plumb prove` needs {what}: `[prove]` in the plumb.toml of the base branch, \
                 or on the command line: plumb prove --tests \"tests/**\" -- <command> {RESULTS}"
            );
            if policy::working_copy_has_prove(changes) {
                text += "\nnote: the plumb.toml in the working copy has a `[prove]` section, \
                         but it is not used: a change must not choose which command is run";
            }
            text
        };
        let (command, source) = match options.command.is_empty() {
            false => (options.command, "command-line"),
            true => (in_policy.command, "policy"),
        };
        ensure!(!command.is_empty(), missing("a test command"));
        ensure!(
            command[1..].iter().any(|arg| arg.contains(RESULTS)),
            "the test command must write its reports to the folder {RESULTS}, for example: \
             dotnet test --logger trx --results-directory {RESULTS}"
        );
        let tests = match options.tests.is_empty() {
            false => options.tests,
            true => in_policy.tests,
        };
        ensure!(!tests.is_empty(), missing("the paths of the tests"));
        let minutes = options.timeout_minutes.or(in_policy.timeout_minutes);
        let minutes = minutes.unwrap_or(DEFAULT_TIMEOUT_MINUTES);
        ensure!(
            minutes > 0.0 && minutes <= 1440.0,
            "the timeout must be more than 0 and at most 1440 minutes"
        );
        Ok(Settings {
            command,
            setup: in_policy.setup,
            tests: tests
                .iter()
                .map(|t| policy::glob(t))
                .collect::<Result<_>>()?,
            timeout: Duration::from_secs_f64(minutes * 60.0),
            source,
        })
    }

    fn is_test(&self, file: &ChangedFile) -> bool {
        self.tests.iter().any(|glob| glob.is_match(&file.path))
    }
}

/// What one run of the tests has come to.
enum RunEnd {
    Results(Results),
    /// Nothing can be concluded from it.
    Nothing(Reason),
}

/// One of the two states that are tested.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    WithChange,
    WithoutChange,
}

impl State {
    fn text(self) -> &'static str {
        match self {
            State::WithChange => "with the change",
            State::WithoutChange => "without the change",
        }
    }
}

pub fn prove(
    changes: &ChangeSet,
    options: Options,
    in_policy: Option<policy::Prove>,
) -> Result<Report> {
    let settings = Settings::new(options, in_policy, changes)?;
    process::watch_interrupts();
    let report = compare(changes, &settings);
    if process::interrupted() {
        // An error at this point is only what the interrupt has caused.
        bail!("interrupted, nothing was concluded");
    }
    report
}

fn compare(changes: &ChangeSet, settings: &Settings) -> Result<Report> {
    let nested = changes.files.iter().filter_map(ChangedFile::folder);
    let nested: Vec<String> = nested.collect();
    let files = || changes.files.iter().filter(|f| !f.repository);
    let tests: Vec<&ChangedFile> = files().filter(|f| settings.is_test(f)).collect();
    let nothing = |code, message: &str| {
        let message = message.to_string();
        let reason = Reason { code, message };
        Ok(Report {
            nested_repositories: nested.clone(),
            ..Report::new(settings, Verdict::NothingToProve, reason)
        })
    };
    if tests.iter().all(|f| f.status == Status::Deleted) {
        return nothing("no-changed-tests", "no test was added or changed");
    }
    if tests.len() == files().count() {
        let text = "no file was changed outside of the tests";
        return nothing("no-changes-outside-tests", text);
    }

    // Everything is read before the first run. That can take minutes, and
    // meanwhile the agent may go on working.
    let mut workspace = Workspace::new(&changes.root)?;
    let all: Vec<&ChangedFile> = files().collect();
    let with_change = workspace.worktree("with", changes, &all)?;
    let without_change = workspace.worktree("without", changes, &tests)?;
    let sources = TestSources::read(changes, &tests)?;

    let inconclusive = |reason, tests, without: Vec<String>, other_tests| Report {
        tests,
        other_tests,
        files_without_new_tests: without,
        nested_repositories: nested.clone(),
        ..Report::new(settings, Verdict::Inconclusive, reason)
    };

    let with = match run(&workspace, State::WithChange, &with_change, settings)? {
        RunEnd::Results(results) => results,
        RunEnd::Nothing(reason) => {
            return Ok(inconclusive(
                reason,
                Vec::new(),
                Vec::new(),
                OtherTests::default(),
            ))
        }
    };
    // The build output can be large.
    workspace.remove(&with_change);
    let (new, without_new) = select::new_tests(&with, &sources.now, &sources.before);
    let mut others = OtherTests {
        fail_with_change: count_others(&with, &new, |_, outcome| outcome == Outcome::Failed),
        ..Default::default()
    };
    if new.is_empty() {
        let message = "the report of the test run has no test that is new or changed in the \
                       changed test files"
            .to_string();
        let reason = Reason {
            code: "no-new-test-in-report",
            message,
        };
        return Ok(inconclusive(reason, Vec::new(), without_new, others));
    }
    if new.iter().any(|t| with[&t.id].outcome != Outcome::Passed) {
        let message = "not every new or changed test passes with the change".to_string();
        let reason = Reason {
            code: "new-test-does-not-pass",
            message,
        };
        let tests = describe(&new, &with, None);
        return Ok(inconclusive(reason, tests, without_new, others));
    }

    let without = match run(&workspace, State::WithoutChange, &without_change, settings)? {
        RunEnd::Results(results) => results,
        RunEnd::Nothing(reason) => {
            let tests = describe(&new, &with, None);
            return Ok(inconclusive(reason, tests, without_new, others));
        }
    };
    others.fail_only_without_change = count_others(&without, &new, |id, outcome| {
        let passed = with.get(id).is_some_and(|r| r.outcome == Outcome::Passed);
        outcome == Outcome::Failed && passed
    });
    let count = |wanted: Option<Outcome>| {
        let outcomes = new.iter().map(|t| without.get(&t.id).map(|r| r.outcome));
        outcomes.filter(|outcome| *outcome == wanted).count()
    };
    let (failed, passed) = (count(Some(Outcome::Failed)), count(Some(Outcome::Passed)));
    let total = new.len();
    let (verdict, code, message) = if failed > 0 {
        let text = format!("{failed} of {total} new or changed tests fail without the change");
        (Verdict::Proven, "fails-without-change", text)
    } else if passed == total {
        let text = "every new or changed test also passes without the change".to_string();
        (Verdict::NotProven, "passes-without-change", text)
    } else {
        let text = "without the change a new or changed test did not run".to_string();
        (Verdict::Inconclusive, "missing-without-change", text)
    };
    Ok(Report {
        tests: describe(&new, &with, Some(&without)),
        other_tests: others,
        files_without_new_tests: without_new,
        nested_repositories: nested,
        ..Report::new(settings, verdict, Reason { code, message })
    })
}

fn describe(new: &[NewTest], with: &Results, without: Option<&Results>) -> Vec<TestReport> {
    let outcome = |results: &Results, test: &NewTest| results.get(&test.id).map(|r| r.outcome);
    new.iter()
        .map(|test| TestReport {
            // The names come from the project and are printed.
            name: format!("{}.{}", test.id.class, test.id.name)
                .trim_start_matches('.')
                .escape_debug()
                .to_string(),
            file: test.file.clone(),
            with_change: outcome(with, test),
            without_change: without.and_then(|results| outcome(results, test)),
        })
        .collect()
}

fn count_others(
    results: &Results,
    new: &[NewTest],
    wanted: impl Fn(&results::TestId, Outcome) -> bool,
) -> usize {
    results
        .iter()
        .filter(|(id, result)| wanted(id, result.outcome) && !new.iter().any(|t| t.id == **id))
        .count()
}

/// The changed test files, now and at the base commit.
#[derive(Default)]
struct TestSources {
    now: Vec<TestFile>,
    before: Vec<String>,
}

impl TestSources {
    fn read(changes: &ChangeSet, tests: &[&ChangedFile]) -> Result<Self> {
        let mut sources = TestSources::default();
        for file in tests {
            if file.status != Status::Added {
                sources.before.extend(changes.read_old(&file.path)?);
            }
            if file.status != Status::Deleted {
                if let Some(text) = changes.read_new(&file.path)? {
                    let path = file.path.clone();
                    sources.now.push(TestFile { path, text });
                }
            }
        }
        sources.now.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(sources)
    }
}

/// Runs the setup and the tests in one of the worktrees.
fn run(
    workspace: &Workspace,
    state: State,
    worktree: &Path,
    settings: &Settings,
) -> Result<RunEnd> {
    let name = match state {
        State::WithChange => "with",
        State::WithoutChange => "without",
    };
    let when = state.text();
    eprintln!("plumb: running the tests {when} ...");
    let results = workspace.folder(&format!("{name}-results"))?;
    let log_path = workspace.file(&format!("{name}.log"));
    let log = File::create(&log_path)?;
    let end = Instant::now() + settings.timeout;

    let mut nothing = None;
    let fail = |code, message| Some(Reason { code, message });
    let no_report_code = match state {
        State::WithChange => "no-report-with-change",
        State::WithoutChange => "no-report-without-change",
    };
    let start = |command: &[String]| match process::run(command, worktree, &log, end) {
        // The program can be a part of the change.
        Err(e) if state == State::WithoutChange => Ok(Err(format!("{e:#} {when}"))),
        other => other.map(Ok),
    };
    if !settings.setup.is_empty() && !process::interrupted() {
        nothing = match start(&settings.setup)? {
            Err(message) => fail("setup-failed", message),
            Ok(Ended::Exit(status)) if status.success() => None,
            Ok(Ended::Exit(status)) => {
                let message = format!("the setup command failed {when} ({status})");
                fail("setup-failed", message)
            }
            Ok(Ended::Timeout) => fail("timeout", format!("timeout in the setup {when}")),
            Ok(Ended::Interrupted) => None,
        };
    }
    let mut found = None;
    if nothing.is_none() && !process::interrupted() {
        let folder = results.to_string_lossy();
        let fill = |arg: &String| arg.replace(RESULTS, &folder);
        let command: Vec<String> = settings.command.iter().map(fill).collect();
        nothing = match start(&command)? {
            Err(message) => fail(no_report_code, message),
            Ok(Ended::Timeout) => fail("timeout", format!("timeout in the tests {when}")),
            Ok(Ended::Interrupted) => None,
            Ok(Ended::Exit(status)) => match results::read(&results) {
                Ok(Some(results)) => {
                    found = Some(results);
                    None
                }
                Ok(None) => fail(no_report_code, no_report(state, status)),
                Err(e) => fail("unreadable-report", format!("{e:#} ({when})")),
            },
        };
    }
    if process::interrupted() {
        bail!("interrupted");
    }
    match (nothing, found) {
        (None, Some(results)) => Ok(RunEnd::Results(results)),
        (Some(reason), _) => {
            show_end(&log_path, when);
            Ok(RunEnd::Nothing(reason))
        }
        (None, None) => bail!("interrupted"),
    }
}

fn no_report(state: State, status: std::process::ExitStatus) -> String {
    let when = state.text();
    let text = format!("the test command wrote no report {when} ({status})");
    match state {
        State::WithChange => text,
        State::WithoutChange => format!(
            "{text}. If it did not build: a new test that uses new code cannot be compiled \
             without the change"
        ),
    }
}

/// The last lines of what the commands have printed. They help to find out
/// what went wrong, and go to the terminal only: they could hold a secret, so
/// they are never part of the report.
fn show_end(log: &Path, when: &str) {
    const LINES: usize = 40;
    let Ok(bytes) = std::fs::read(log) else {
        return;
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    if lines.is_empty() {
        return;
    }
    eprintln!("plumb: the end of the output {when}:");
    for line in &lines[lines.len().saturating_sub(LINES)..] {
        eprintln!("  | {}", printable(line));
    }
}

/// A line without colours and other control sequences.
fn printable(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // `ESC [ ... letter` is a colour or a cursor movement.
            if chars.clone().next() == Some('[') {
                chars.next();
                chars.by_ref().find(|c| ('@'..='~').contains(c));
            }
        } else if c == '\t' || !c.is_control() {
            out.push(c);
        }
    }
    out
}

pub fn print_human(report: &Report) {
    println!(
        "plumb: {}: {}",
        report.verdict.as_str(),
        report.reason.message
    );
    let shown = |outcome: Option<Outcome>| outcome.map_or("did not run", Outcome::as_str);
    for test in &report.tests {
        println!(
            "  {}  ({})\n    with the change: {}, without it: {}",
            test.name,
            test.file,
            shown(test.with_change),
            shown(test.without_change)
        );
    }
    let useless = |t: &&TestReport| t.without_change == Some(Outcome::Passed);
    let useless = report.tests.iter().filter(useless).count();
    if report.verdict == Verdict::Proven && useless > 0 {
        println!("note: {useless} new or changed test(s) also pass without the change");
    }
    if report.verdict == Verdict::NotProven {
        println!(
            "note: if this change fixes a bug, the tests do not catch it. For a refactoring \
             or tests of existing behaviour this is normal"
        );
    }
    let others = &report.other_tests;
    if others.fail_with_change > 0 {
        println!(
            "note: {} other test(s) fail with the change",
            others.fail_with_change
        );
    }
    if others.fail_only_without_change > 0 {
        println!(
            "note: {} test(s) that are not new pass with the change and fail without it",
            others.fail_only_without_change
        );
    }
    for path in &report.files_without_new_tests {
        println!("note: no new or changed test of {path} is in the report");
    }
    for path in &report.nested_repositories {
        println!("note: {path} is a git repository of its own and was left out of both runs");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_loses_its_control_sequences() {
        assert_eq!(printable("a\u{1b}[31mred\u{1b}[0m\tb\u{7}\r"), "ared\tb");
        assert_eq!(printable("\u{1b}[2K\u{1b}"), "");
        assert_eq!(printable("\u{1b}[12"), "");
    }
}
