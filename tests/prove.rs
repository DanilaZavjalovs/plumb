//! End-to-end tests of `plumb prove`.
//!
//! The test runner is a stand-in, so that no .NET is needed: this very test
//! program, started by plumb with a filter for the ignored test
//! [`stand_in_runner`]. It understands just enough of the C# in these tests to
//! give them a result, and writes a TRX report like `dotnet test`.

mod common;

use common::{isolate, Repo, Run};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

// ---------------------------------------------------------- the stand-in

/// Turns this program into the stand-in; without it the ignored tests below
/// do nothing.
const ROLE: &str = "PLUMB_TEST_ROLE";
/// A file outside the repository that a running stand-in keeps growing.
const BEAT: &str = "PLUMB_TEST_BEAT";
/// A file that a running stand-in overwrites, as an agent might meanwhile.
const EDIT: &str = "PLUMB_TEST_EDIT";
const OUTPUT: &str = "text-that-only-the-test-run-prints";

fn part(line: &str, call: &str) -> Option<Vec<String>> {
    let args = line.trim().strip_prefix(call)?.strip_prefix('(')?;
    let args = args.rsplit_once(')')?.0;
    let args = args.split(',').map(|a| a.trim().trim_matches('"'));
    Some(args.map(String::from).collect())
}

fn contains(file: &str, text: &str) -> bool {
    fs::read_to_string(file).is_ok_and(|content| content.contains(text))
}

/// Writes to the file named by `BEAT` until somebody stops this process.
fn beat() -> ! {
    use std::io::Write;
    let path = std::env::var(BEAT).expect("path");
    for _ in 0..600 {
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open");
        file.write_all(b".").expect("write");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::process::exit(0)
}

/// Hangs, with a child process of its own.
fn hang() -> ! {
    let exe = std::env::current_exe().unwrap();
    let _child = Command::new(exe)
        .args(["stand_in_child", "--exact", "--ignored"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start a child");
    std::thread::sleep(Duration::from_secs(30));
    std::process::exit(0)
}

#[test]
#[ignore = "started by stand_in_runner"]
fn stand_in_child() {
    if std::env::var_os(ROLE).is_some() {
        beat();
    }
}

#[test]
#[ignore = "started by plumb as the setup command"]
fn stand_in_setup() {
    if std::env::var_os(ROLE).is_some() {
        if Path::new("src/broken-setup.txt").exists() {
            println!("the setup is broken");
            std::process::exit(3);
        }
        fs::write("prepared.txt", "yes").unwrap();
    }
}

struct Case {
    class: String,
    name: String,
    display: String,
    outcome: &'static str,
}

/// The tests in one file, with their results.
fn run_file(text: &str) -> Vec<Case> {
    let namespace = text
        .lines()
        .find_map(|l| l.strip_prefix("namespace "))
        .map_or("", |n| n.trim_end_matches(';'));
    let mut cases = Vec::new();
    let mut class = String::new();
    let mut rows: Vec<String> = Vec::new();
    let mut skip = false;
    let lines: Vec<&str> = text.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        if let Some((_, name)) = line.split_once("public class ") {
            class = format!("{namespace}.{}", name.trim());
        }
        rows.extend(part(line, "[InlineData").map(|args| args.join(",")));
        skip |= line.contains("Skip =");
        let Some((_, rest)) = line.split_once("public void ") else {
            continue;
        };
        let name = rest.split('(').next().unwrap().to_string();
        let body: Vec<&str> = lines[i + 1..]
            .iter()
            .take_while(|l| !l.contains("public void "))
            .copied()
            .collect();
        for row in rows.drain(..).map(Some).chain([None]) {
            let has_rows = cases
                .last()
                .is_some_and(|c: &Case| c.name == name && c.class == class);
            if row.is_none() && has_rows {
                continue;
            }
            let passes = body.iter().all(|line| {
                let fill = |arg: &str| match (arg, &row) {
                    ("text", Some(row)) => row.clone(),
                    _ => arg.to_string(),
                };
                if let Some(args) = part(line, "Expect") {
                    return contains(&args[0], &fill(&args[1]));
                }
                if let Some(args) = part(line, "ExpectAbsent") {
                    return !Path::new(&args[0]).exists();
                }
                true
            });
            cases.push(Case {
                class: class.clone(),
                display: match &row {
                    Some(row) => format!("{class}.{name}(text: &quot;{row}&quot;)"),
                    None => format!("{class}.{name}"),
                },
                name: name.clone(),
                outcome: match (skip, passes) {
                    (true, _) => "NotExecuted",
                    (_, true) => "Passed",
                    (_, false) => "Failed",
                },
            });
        }
        skip = false;
    }
    cases
}

fn trx(cases: &[Case]) -> String {
    let results: String = cases
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "<UnitTestResult testId=\"{i}\" testName=\"{}\" outcome=\"{}\" />",
                c.display, c.outcome
            )
        })
        .collect();
    let definitions: String = cases
        .iter()
        .enumerate()
        .map(|(i, c)| {
            format!(
                "<UnitTest name=\"{}\" id=\"{i}\"><TestMethod className=\"{}\" name=\"{}\" /></UnitTest>",
                c.display, c.class, c.name
            )
        })
        .collect();
    format!(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <TestRun xmlns=\"http://microsoft.com/schemas/VisualStudio/TeamTest/2010\">\
         <Results>{results}</Results><TestDefinitions>{definitions}</TestDefinitions></TestRun>"
    )
}

#[test]
#[ignore = "started by plumb as the test command"]
fn stand_in_runner() {
    if std::env::var_os(ROLE).is_none() {
        return;
    }
    println!("{OUTPUT}");
    if let Some(path) = std::env::var_os(EDIT) {
        fs::write(path, "changed meanwhile").unwrap();
    }
    let results = PathBuf::from(std::env::args().next_back().unwrap());
    let mut files: Vec<PathBuf> = fs::read_dir("tests")
        .map(|all| all.map(|f| f.unwrap().path()).collect())
        .unwrap_or_default();
    files.retain(|f| f.extension().is_some_and(|e| e == "cs"));
    files.sort();
    let texts: Vec<String> = files
        .iter()
        .map(|f| fs::read_to_string(f).unwrap())
        .collect();
    for line in texts.iter().flat_map(|t| t.lines()) {
        // Like a call of a method that does not exist: nothing is built.
        if part(line, "Needs").is_some_and(|args| !Path::new(&args[0]).exists()) {
            println!("error CS0103: {} does not exist", line.trim());
            std::process::exit(1);
        }
        if part(line, "HangIf").is_some_and(|args| contains(&args[0], &args[1])) {
            hang();
        }
    }
    let cases: Vec<Case> = texts.iter().flat_map(|t| run_file(t)).collect();
    fs::create_dir_all(&results).unwrap();
    fs::write(results.join("run.trx"), trx(&cases)).unwrap();
    let failed = cases.iter().any(|c| c.outcome == "Failed");
    std::process::exit(i32::from(failed));
}

// --------------------------------------------------------------- helpers

/// This program as a command for plumb, written as a TOML list.
fn stand_in(test: &str, last: &str) -> String {
    let exe = std::env::current_exe().unwrap();
    let exe = exe.display();
    format!("['{exe}', '{test}', '--exact', '--ignored', '--nocapture', '{last}']")
}

fn policy() -> String {
    let command = stand_in("stand_in_runner", "{results}");
    format!("[prove]\ncommand = {command}\ntests = [\"tests/**\"]\ntimeout_minutes = 1\n")
}

/// A C# test class with these methods: `(name, statement)`.
fn test_class(class: &str, methods: &[(&str, &str)]) -> String {
    let methods: Vec<String> = methods
        .iter()
        .map(|(name, line)| {
            format!("    [Fact]\n    public void {name}()\n    {{\n        {line};\n    }}\n")
        })
        .collect();
    format!(
        "namespace Shop.Tests;\n\npublic class {class}\n{{\n{}}}\n",
        methods.join("\n")
    )
}

const OLD_TEST: (&str, &str) = ("Exists", "Expect(\"src/price.txt\", \"price\")");
/// Fails without the fix.
const GOOD_TEST: (&str, &str) = ("Rounds", "Expect(\"src/price.txt\", \"rounded\")");
/// Passes without the fix as well.
const USELESS_TEST: (&str, &str) = ("IsThere", "Expect(\"src/price.txt\", \"price\")");
const TESTS: &str = "tests/PriceTests.cs";

/// A repository with a bug, a test that does not see it, and the policy.
/// `feature` is checked out.
fn shop() -> Repo {
    let repo = Repo::new(&[
        ("plumb.toml", &policy()),
        ("src/price.txt", "price: truncated\n"),
        (TESTS, &test_class("PriceTests", &[OLD_TEST])),
    ]);
    repo.branch("feature");
    repo
}

fn fix(repo: &Repo) {
    repo.write("src/price.txt", "price: rounded\n");
}

fn add_tests(repo: &Repo, tests: &[(&str, &str)]) {
    let all = [&[OLD_TEST], tests].concat();
    repo.write(TESTS, &test_class("PriceTests", &all));
}

/// Everything that `prove` must leave alone: each file with its content, the
/// index byte by byte, and what git knows about worktrees and refs.
fn state(repo: &Repo) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            // New objects may appear there; they change nothing.
            if path.ends_with(".git/objects") {
                continue;
            }
            out.push((path.display().to_string(), Vec::new()));
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.last_mut().unwrap().1 = fs::read(&path).unwrap();
            }
        }
    }
    // The first `git status` may write the index; plumb does the same.
    repo.git(&["status"]);
    let mut out = Vec::new();
    walk(repo.path(), &mut out);
    out.sort();
    out
}

/// Runs `plumb prove`. Its temporary folder must be empty in the end, and the
/// repository as it was.
fn prove(repo: &Repo, args: &[&str]) -> Run {
    prove_env(repo, args, &[])
}

fn prove_env(repo: &Repo, args: &[&str], env: &[(&str, &str)]) -> Run {
    let temp = tempfile::tempdir().unwrap();
    let at = temp.path().to_str().unwrap();
    let common = [(ROLE, "1"), ("TMP", at), ("TEMP", at), ("TMPDIR", at)];
    let before = state(repo);
    let run = repo.plumb_env(
        &[&["prove", "--base", "main"], args].concat(),
        &[&common, env].concat(),
    );
    assert!(before == state(repo), "the repository was changed");
    let left: Vec<_> = fs::read_dir(temp.path()).unwrap().collect();
    assert!(left.is_empty(), "left behind: {left:?}\n{}", run.stderr);
    run
}

fn report(repo: &Repo) -> Value {
    let run = prove(repo, &["--format", "json"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    run.json()
}

/// `(name, with the change, without it)` for every test in the report.
fn tests_of(report: &Value) -> Vec<(&str, &str, &str)> {
    let tests = report["tests"].as_array().expect("tests");
    tests
        .iter()
        .map(|t| {
            let s = |k: &str| t[k].as_str().unwrap_or("-");
            (s("name"), s("with_change"), s("without_change"))
        })
        .collect()
}

fn reason(report: &Value) -> &str {
    report["reason"]["code"].as_str().unwrap_or("-")
}

// -------------------------------------------------------------- verdicts

#[test]
fn a_test_that_fails_without_the_fix_is_proven() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    let want = [("Shop.Tests.PriceTests.Rounds", "passed", "failed")];
    assert_eq!(tests_of(&got), want);
    assert_eq!(got["tests"][0]["file"], TESTS);
    let run = prove(&repo, &["--require-proven"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert!(run.stdout.contains("proven"), "{}", run.stdout);
}

#[test]
fn a_test_that_passes_without_the_fix_is_not_proven() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[USELESS_TEST]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "not-proven", "{got:#}");
    let want = [("Shop.Tests.PriceTests.IsThere", "passed", "passed")];
    assert_eq!(tests_of(&got), want);
    // It only blocks when asked to.
    assert_eq!(prove(&repo, &[]).code, 0);
    assert_eq!(prove(&repo, &["--require-proven"]).code, 1);
}

#[test]
fn one_good_test_is_enough_and_the_useless_one_is_named() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[USELESS_TEST, GOOD_TEST]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    let want = [
        ("Shop.Tests.PriceTests.IsThere", "passed", "passed"),
        ("Shop.Tests.PriceTests.Rounds", "passed", "failed"),
    ];
    assert_eq!(tests_of(&got), want);
    let text = prove(&repo, &[]).stdout;
    assert!(text.contains("Shop.Tests.PriceTests.IsThere"), "{text}");
}

#[test]
fn a_changed_test_counts_like_a_new_one() {
    let repo = shop();
    fix(&repo);
    let (name, _) = OLD_TEST;
    repo.write(TESTS, &test_class("PriceTests", &[(name, GOOD_TEST.1)]));
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    assert_eq!(tests_of(&got).len(), 1);
}

#[test]
fn a_new_row_of_a_theory_counts() {
    let theory = |rows: &str| {
        format!(
            "namespace Shop.Tests;\npublic class PriceTests\n{{\n    [Theory]\n{rows}    \
             public void Has(string text)\n    {{\n        Expect(\"src/price.txt\", text);\n    }}\n}}\n"
        )
    };
    let repo = shop();
    repo.git(&["checkout", "-q", "main"]);
    repo.write(TESTS, &theory("    [InlineData(\"price\")]\n"));
    repo.commit("theory");
    repo.git(&["checkout", "-q", "-B", "feature"]);
    fix(&repo);
    let rows = "    [InlineData(\"price\")]\n    [InlineData(\"rounded\")]\n";
    repo.write(TESTS, &theory(rows));
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    let want = [("Shop.Tests.PriceTests.Has", "passed", "failed")];
    assert_eq!(tests_of(&got), want);
}

#[test]
fn an_old_test_that_fails_without_the_change_proves_nothing_about_the_new_one() {
    // Red at the base, in the same file and in another one.
    let red = ("WasRed", GOOD_TEST.1);
    let repo = shop();
    repo.git(&["checkout", "-q", "main"]);
    repo.write(TESTS, &test_class("PriceTests", &[OLD_TEST, red]));
    repo.write("tests/OtherTests.cs", &test_class("OtherTests", &[red]));
    repo.commit("red tests");
    repo.git(&["checkout", "-q", "-B", "feature"]);
    fix(&repo);
    let all = [OLD_TEST, red, USELESS_TEST];
    repo.write(TESTS, &test_class("PriceTests", &all));
    let got = report(&repo);
    assert_eq!(got["verdict"], "not-proven", "{got:#}");
    let want = [("Shop.Tests.PriceTests.IsThere", "passed", "passed")];
    assert_eq!(tests_of(&got), want);
    // But it is not kept quiet.
    assert_eq!(got["other_tests"]["fail_only_without_change"], 2, "{got:#}");
}

#[test]
fn a_new_test_that_does_not_build_without_the_change_is_inconclusive() {
    let repo = shop();
    fix(&repo);
    repo.write("src/api.txt", "new");
    let test = ("CallsNewCode", "Needs(\"src/api.txt\")");
    add_tests(&repo, &[test, GOOD_TEST]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "no-report-without-change");
    let run = prove(&repo, &["--require-proven"]);
    assert_eq!(run.code, 2, "not checked is not the same as not proven");
    // Here the output of the test run is what helps.
    assert!(run.stderr.contains("error CS0103"), "{}", run.stderr);
}

#[test]
fn a_build_that_fails_with_the_change_is_inconclusive() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[("Broken", "Needs(\"src/no-such-file.txt\")")]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "no-report-with-change");
}

#[test]
fn a_new_test_that_fails_or_is_skipped_with_the_change_is_inconclusive() {
    let repo = shop();
    fix(&repo);
    let red = ("Red", "Expect(\"src/price.txt\", \"free\")");
    add_tests(&repo, &[GOOD_TEST, red]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "new-test-does-not-pass");
    let want = [
        ("Shop.Tests.PriceTests.Red", "failed", "-"),
        ("Shop.Tests.PriceTests.Rounds", "passed", "-"),
    ];
    assert_eq!(tests_of(&got), want);

    let skipped = test_class("PriceTests", &[OLD_TEST, GOOD_TEST]);
    let at = skipped.rfind("[Fact]").unwrap();
    let (before, after) = skipped.split_at(at);
    let after = after.replacen("[Fact]", "[Fact(Skip = \"later\")]", 1);
    repo.write(TESTS, &format!("{before}{after}"));
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(tests_of(&got)[0].1, "skipped");
}

#[test]
fn a_change_in_a_helper_only_is_inconclusive() {
    let repo = shop();
    fix(&repo);
    repo.write(
        "tests/Helper.cs",
        "namespace Shop.Tests;\nclass Helper { }\n",
    );
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "no-new-test-in-report");
}

#[test]
fn test_files_without_a_new_test_in_the_report_are_named() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    // The runner does not look into subfolders.
    let far = "tests/deep/FarTests.cs";
    repo.write(far, &test_class("FarTests", &[GOOD_TEST]));
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    assert_eq!(got["files_without_new_tests"], serde_json::json!([far]));
    assert!(prove(&repo, &[]).stdout.contains(far));
}

#[test]
fn a_test_file_that_only_moved_has_no_new_tests() {
    let repo = shop();
    fix(&repo);
    fs::rename(
        repo.path().join(TESTS),
        repo.path().join("tests/MovedTests.cs"),
    )
    .unwrap();
    let got = report(&repo);
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "no-new-test-in-report");
}

#[test]
fn without_changed_tests_or_code_there_is_nothing_to_prove() {
    let repo = shop();
    let nothing = |repo: &Repo| {
        let run = prove(repo, &["--require-proven", "--format", "json"]);
        assert_eq!(run.code, 0, "{}", run.stderr);
        let got = run.json();
        assert_eq!(got["verdict"], "nothing-to-prove", "{got:#}");
        assert!(!run.stderr.contains("running"), "{}", run.stderr);
        reason(&got).to_string()
    };
    assert_eq!(nothing(&repo), "no-changed-tests");
    fix(&repo);
    assert_eq!(nothing(&repo), "no-changed-tests");
    let repo = shop();
    add_tests(&repo, &[USELESS_TEST]);
    assert_eq!(nothing(&repo), "no-changes-outside-tests");
    let repo = shop();
    fix(&repo);
    repo.remove(TESTS);
    assert_eq!(nothing(&repo), "no-changed-tests");
}

#[test]
fn a_nested_repository_is_named_because_it_is_left_out() {
    let repo = shop();
    repo.git(&["init", "-q", "lib"]);
    repo.git(&["-C", "lib", "commit", "-q", "--allow-empty", "-m", "x"]);
    add_tests(&repo, &[GOOD_TEST]);
    let lib = serde_json::json!(["lib/"]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "nothing-to-prove", "{got:#}");
    assert_eq!(got["nested_repositories"], lib, "{got:#}");
    fix(&repo);
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    assert_eq!(got["nested_repositories"], lib, "{got:#}");
    assert!(prove(&repo, &[]).stdout.contains("note: lib/"));
}

// ------------------------------------------------------- what is compared

#[test]
fn committed_staged_unstaged_and_untracked_changes_all_count() {
    // Each file on its own decides about one of the tests.
    let names = ["committed", "staged", "unstaged", "untracked"];
    let repo = shop();
    repo.git(&["checkout", "-q", "main"]);
    for name in &names[..3] {
        repo.write(&format!("src/{name}.txt"), "old");
    }
    repo.commit("files");
    repo.git(&["checkout", "-q", "-B", "feature"]);
    let lines = names.map(|n| format!("Expect(\"src/{n}.txt\", \"new\")"));
    let tests: Vec<(&str, &str)> = names
        .iter()
        .zip(&lines)
        .map(|(n, l)| (*n, l.as_str()))
        .collect();
    repo.write("src/committed.txt", "new");
    repo.commit("committed");
    repo.write("src/staged.txt", "new");
    repo.git(&["add", "-A"]);
    repo.write("src/unstaged.txt", "new");
    repo.write("src/untracked.txt", "new");
    repo.write("tests/NewTests.cs", &test_class("NewTests", &tests));
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    let all = tests_of(&got);
    assert_eq!(all.len(), 4, "{got:#}");
    assert!(all.iter().all(|t| t.1 == "passed" && t.2 == "failed"));
}

#[test]
fn a_deleted_file_is_back_without_the_change() {
    let repo = shop();
    repo.git(&["checkout", "-q", "main"]);
    repo.write("src/legacy/old.txt", "old");
    repo.commit("legacy");
    repo.git(&["checkout", "-q", "-B", "feature"]);
    repo.remove("src/legacy/old.txt");
    add_tests(&repo, &[("Gone", "ExpectAbsent(\"src/legacy/old.txt\")")]);
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
}

#[test]
fn edits_during_the_run_do_not_count() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    let path = repo.path().join(TESTS);
    let env = [(ROLE, "1"), (EDIT, path.to_str().unwrap())];
    let args = ["prove", "--base", "main", "--format", "json"];
    let run = repo.plumb_env(&args, &env);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["verdict"], "proven", "{}", run.stdout);
    assert_eq!(fs::read_to_string(path).unwrap(), "changed meanwhile");
}

#[test]
fn changes_behind_an_index_flag_are_carried_over() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let repo = shop();
        repo.git(&["update-index", flag, "src/price.txt"]);
        fix(&repo);
        add_tests(&repo, &[GOOD_TEST]);
        let got = report(&repo);
        assert_eq!(got["verdict"], "proven", "{flag}: {got:#}");
    }
}

/// A script that only starts what it is given.
fn write_tool(repo: &Repo) {
    repo.write("src/tool", "#!/bin/sh\nexec \"$@\"\n");
    repo.write("src/tool.cmd", "@%*\r\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let tool = repo.path().join("src/tool");
        fs::set_permissions(tool, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn a_command_that_the_change_adds_is_inconclusive() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    let exe = std::env::current_exe().unwrap();
    let args = [
        "--format",
        "json",
        "--",
        "src/tool",
        exe.to_str().unwrap(),
        "stand_in_runner",
        "--exact",
        "--ignored",
        "{results}",
    ];
    // Not there at all: a mistake in the settings.
    let run = prove(&repo, &args);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.stderr.contains("src/tool"), "{}", run.stderr);
    // Only without the change: nobody's mistake, and no failed test either.
    write_tool(&repo);
    let run = prove(&repo, &args);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let got = run.json();
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "no-report-without-change");
    assert_eq!(tests_of(&got)[0].1, "passed");
}

#[cfg(unix)]
#[test]
fn links_are_carried_over_as_links() {
    let repo = shop();
    fix(&repo);
    let link = repo.path().join("src/link.txt");
    std::os::unix::fs::symlink("price.txt", link).unwrap();
    add_tests(
        &repo,
        &[("ByLink", "Expect(\"src/link.txt\", \"rounded\")")],
    );
    assert_eq!(report(&repo)["verdict"], "proven");
}

// -------------------------------------------------- where commands come from

#[test]
fn a_command_from_the_working_copy_is_never_run() {
    let repo = Repo::new(&[
        ("src/price.txt", "price: truncated\n"),
        (TESTS, &test_class("PriceTests", &[OLD_TEST])),
    ]);
    repo.branch("feature");
    repo.write("plumb.toml", &policy());
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    let run = prove(&repo, &[]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.stderr.contains("working copy"), "{}", run.stderr);
    assert!(!run.stderr.contains(OUTPUT), "{}", run.stderr);

    // On the command line it is the user who says it.
    let exe = std::env::current_exe().unwrap();
    let command = [
        "--tests",
        "tests/**",
        "--format",
        "json",
        "--",
        exe.to_str().unwrap(),
        "stand_in_runner",
        "--exact",
        "--ignored",
        "{results}",
    ];
    let run = prove(&repo, &command);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["verdict"], "proven");
    assert_eq!(run.json()["command_source"], "command-line");
}

#[test]
fn a_change_cannot_replace_the_command_or_the_test_paths() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[USELESS_TEST]);
    repo.write(
        "plumb.toml",
        "[prove]\ncommand = [\"no-such-program\", \"{results}\"]\ntests = [\"**\"]\n",
    );
    let got = report(&repo);
    assert_eq!(got["verdict"], "not-proven", "{got:#}");
    assert_eq!(got["command_source"], "policy");
    assert_eq!(got["policy"]["source"], "base");
}

#[test]
fn incomplete_settings_are_a_tool_error() {
    let runner = stand_in("stand_in_runner", "{results}");
    let without_results = stand_in("stand_in_runner", "out");
    for (text, part) in [
        (String::new(), "command"),
        ("[prove]\ntests = [\"tests/**\"]\n".into(), "command"),
        (format!("[prove]\ncommand = {runner}\n"), "tests"),
        (
            format!("[prove]\ncommand = {without_results}\ntests = [\"tests/**\"]\n"),
            "{results}",
        ),
        (
            format!("[prove]\ncommand = {runner}\ntests = [\"tests/[\"]\n"),
            "invalid glob",
        ),
        (
            format!("[prove]\ncommand = {runner}\ntests = [\"t\"]\ntimeout_minutes = 0\n"),
            "timeout",
        ),
        ("[prove]\ncomand = []\n".into(), "comand"),
        (
            "[prove]\ncommand = [\"no-such-program\", \"{results}\"]\ntests = [\"tests/**\"]\n"
                .into(),
            "no-such-program",
        ),
    ] {
        let repo = Repo::new(&[("plumb.toml", &text), ("src/price.txt", "truncated")]);
        repo.branch("feature");
        fix(&repo);
        add_tests(&repo, &[GOOD_TEST]);
        let run = prove(&repo, &[]);
        assert_eq!(run.code, 2, "{text}: {}", run.stdout);
        assert!(run.stderr.contains(part), "{text}: {}", run.stderr);
    }
}

#[test]
fn check_accepts_the_prove_section() {
    let repo = shop();
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 0, "{}", run.stderr);
}

#[test]
fn the_setup_command_runs_before_each_run() {
    let repo = Repo::new(&[
        (
            "plumb.toml",
            &format!("{}setup = {}\n", policy(), stand_in("stand_in_setup", "x")),
        ),
        ("src/price.txt", "price: truncated\n"),
    ]);
    repo.branch("feature");
    fix(&repo);
    let prepared = ("Prepared", "Expect(\"prepared.txt\", \"yes\")");
    repo.write(TESTS, &test_class("PriceTests", &[GOOD_TEST, prepared]));
    let got = report(&repo);
    assert_eq!(got["verdict"], "proven", "{got:#}");
    let want = [
        ("Shop.Tests.PriceTests.Prepared", "passed", "passed"),
        ("Shop.Tests.PriceTests.Rounds", "passed", "failed"),
    ];
    assert_eq!(tests_of(&got), want);

    repo.write("src/broken-setup.txt", "");
    let run = prove(&repo, &["--format", "json"]);
    assert_eq!(run.json()["verdict"], "inconclusive");
    assert_eq!(reason(&run.json()), "setup-failed");
    assert!(run.stderr.contains("the setup is broken"), "{}", run.stderr);
}

// ------------------------------------------------------- leaving no trace

#[test]
fn hooks_and_git_variables_do_not_get_in_the_way() {
    let repo = shop();
    let marker = repo.path().join(".git/hook-ran");
    let hook = format!(
        "#!/bin/sh\necho ran >> '{}'\n",
        marker.display().to_string().replace('\\', "/")
    );
    repo.write(".git/hooks/post-checkout", &hook);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.path().join(".git/hooks/post-checkout");
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    // As in a git hook. `prove_env` compares the index byte by byte.
    let git_dir = repo.path().join(".git");
    let index = git_dir.join("index");
    let env = [
        ("GIT_DIR", git_dir.to_str().unwrap()),
        ("GIT_INDEX_FILE", index.to_str().unwrap()),
    ];
    let run = prove_env(&repo, &["--format", "json"], &env);
    assert_eq!(run.code, 0, "{}", run.stderr);
    assert_eq!(run.json()["verdict"], "proven");
    assert!(!marker.exists(), "a hook was run");
}

#[test]
fn the_output_of_the_tests_stays_out_of_the_report() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[GOOD_TEST]);
    let out = tempfile::tempdir().unwrap();
    let evidence = out.path().join("evidence.json");
    let args = ["--evidence", evidence.to_str().unwrap()];
    let run = prove(&repo, &args);
    assert_eq!(run.code, 0, "{}", run.stderr);
    let text = fs::read_to_string(&evidence).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap()["verdict"],
        "proven"
    );
    for text in [&text, &run.stdout, &run.stderr] {
        assert!(!text.contains(OUTPUT), "{text}");
    }
}

/// Waits until a file stops growing; fails if it goes on for ten seconds.
fn assert_quiet(beat: &Path) {
    let size = || fs::metadata(beat).map_or(0, |m| m.len());
    assert!(size() > 0, "the child process has never run");
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let before = size();
        std::thread::sleep(Duration::from_millis(400));
        if size() == before {
            return;
        }
        assert!(Instant::now() < end, "a child process is still running");
    }
}

#[test]
fn a_timeout_is_inconclusive_and_stops_every_process() {
    let repo = shop();
    fix(&repo);
    let hangs = ("Hangs", "HangIf(\"src/price.txt\", \"truncated\")");
    add_tests(&repo, &[GOOD_TEST, hangs]);
    let out = tempfile::tempdir().unwrap();
    let beat = out.path().join("beat");
    let run = prove_env(
        &repo,
        &["--format", "json", "--timeout-minutes", "0.1"],
        &[(BEAT, beat.to_str().unwrap())],
    );
    assert_eq!(run.code, 0, "{}", run.stderr);
    let got = run.json();
    assert_eq!(got["verdict"], "inconclusive", "{got:#}");
    assert_eq!(reason(&got), "timeout");
    assert_quiet(&beat);
}

/// Asks plumb to stop, like Ctrl+C in a terminal.
#[cfg(unix)]
fn interrupt(pid: u32) {
    let status = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status();
    assert!(status.unwrap().success());
}

#[cfg(windows)]
fn interrupt(pid: u32) {
    use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_BREAK_EVENT};
    // Ctrl+C itself cannot be sent to one process group, Ctrl+Break can.
    let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_BREAK_EVENT, pid) };
    assert_ne!(sent, 0, "{}", std::io::Error::last_os_error());
}

#[test]
fn an_interrupt_stops_every_process_and_cleans_up() {
    let repo = shop();
    fix(&repo);
    add_tests(&repo, &[("Hangs", "HangIf(\"src/price.txt\", \"price\")")]);
    let before = state(&repo);
    let out: TempDir = tempfile::tempdir().unwrap();
    let (beat, temp) = (out.path().join("beat"), out.path().join("temp"));
    fs::create_dir(&temp).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plumb"));
    isolate(&mut cmd, repo.path());
    cmd.args(["prove", "--base", "main"])
        .current_dir(repo.path())
        .env(ROLE, "1")
        .env(BEAT, &beat)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in ["TMP", "TEMP", "TMPDIR"] {
        cmd.env(name, &temp);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP);
    }
    let plumb = cmd.spawn().unwrap();
    let end = Instant::now() + Duration::from_secs(25);
    // The file is there a moment before the first beat is in it.
    while fs::metadata(&beat).map_or(0, |m| m.len()) == 0 {
        assert!(Instant::now() < end, "the tests were never started");
        std::thread::sleep(Duration::from_millis(50));
    }
    interrupt(plumb.id());
    let done = plumb.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&done.stderr);
    assert_eq!(done.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("interrupted"), "{stderr}");
    assert_quiet(&beat);
    assert_eq!(fs::read_dir(&temp).unwrap().count(), 0, "{stderr}");
    assert!(before == state(&repo), "the repository was changed");
}
