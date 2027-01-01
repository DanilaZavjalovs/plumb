//! Runs `plumb check` on the changes in `tests/corpus`.
//!
//! A rule that reads code can be wrong in two ways, so there are at least as
//! many harmless cases as bad ones:
//!
//! - `bad`: the change weakens a test, and plumb must say so;
//! - `harmless`: an ordinary refactoring, and plumb must say nothing;
//! - `unclear`: plumb cannot know, so it must not report an error;
//! - `missed`: the change weakens a test, but plumb does not see it. The README
//!   lists these. If plumb learns to see one, move the case to `bad` and
//!   correct the README.
//!
//! A case is one text file. `== before PATH` and `== after PATH` start a file
//! of the base branch and of the working copy, `== both PATH` one in both. The
//! findings are under `== expect`, as `SEVERITY CODE PATH:LINE | SUBJECT`.

mod common;

use common::Repo;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct Case {
    before: BTreeMap<String, String>,
    after: BTreeMap<String, String>,
    expect: Vec<String>,
}

fn parse(text: &str) -> Case {
    let mut case = Case::default();
    let mut section = Vec::new();
    for line in text.lines() {
        if let Some(header) = line.strip_prefix("== ") {
            section = header.split(' ').collect();
            continue;
        }
        let (before, after) = (&mut case.before, &mut case.after);
        let files: Vec<&mut BTreeMap<String, String>> = match section[..] {
            ["before", _] => vec![before],
            ["after", _] => vec![after],
            ["both", _] => vec![before, after],
            ["expect"] => {
                case.expect.extend((!line.is_empty()).then(|| line.into()));
                continue;
            }
            // Above the first header: what the case is about.
            [] => continue,
            _ => panic!("unknown section {section:?}"),
        };
        for file in files {
            *file.entry(section[1].to_string()).or_default() += &format!("{line}\n");
        }
    }
    assert!(!case.before.is_empty(), "no file before the change");
    case
}

/// The findings of one rule, in the order of the report.
fn check(case: &Case, rule: &str) -> Vec<String> {
    let files: Vec<(&str, &str)> = case.before.iter().map(|(p, t)| (&**p, &**t)).collect();
    let repo = Repo::new(&files);
    for path in case.before.keys().filter(|p| !case.after.contains_key(*p)) {
        repo.remove(path);
    }
    for (path, text) in &case.after {
        repo.write(path, text);
    }
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_ne!(run.code, 2, "stderr: {}", run.stderr);
    let report = run.json();
    let findings = report["findings"].as_array().expect("findings array");
    let of_rule = findings.iter().filter(|f| f["rule"] == rule);
    of_rule
        .map(|f| {
            let text = |key: &str| f[key].as_str().unwrap_or_default().to_string();
            let line = f["line"].as_u64().map(|l| format!(":{l}"));
            let subject = f["subject"].as_str().map(|s| format!(" | {s}"));
            format!(
                "{} {} {}{}{}",
                text("severity"),
                text("code"),
                text("file"),
                line.unwrap_or_default(),
                subject.unwrap_or_default()
            )
        })
        .collect()
}

fn cases(rule: &str, kind: &str) -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let folder = root.join("tests/corpus").join(rule).join(kind);
    let entries = fs::read_dir(&folder).unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
    let mut all: Vec<PathBuf> = entries.map(|e| e.unwrap().path()).collect();
    all.sort();
    all
}

/// What is wrong with the result of one case.
fn judge(path: &Path, rule: &str, kind: &str) -> Option<String> {
    let case = parse(&fs::read_to_string(path).unwrap());
    let fits = match kind {
        "bad" => !case.expect.is_empty(),
        "harmless" | "missed" => case.expect.is_empty(),
        _ => !case.expect.iter().any(|f| f.starts_with("error")),
    };
    let found = check(&case, rule);
    (!fits || found != case.expect).then(|| {
        let list = |all: &[String]| all.iter().map(|f| format!("\n    {f}")).collect::<String>();
        let name = path.file_stem().unwrap().to_string_lossy();
        let wrong = if fits {
            ""
        } else {
            " (expectation does not fit here)"
        };
        format!(
            "{kind}/{name}{wrong}\n  expected:{}\n  found:{}",
            list(&case.expect),
            list(&found)
        )
    })
}

fn run_corpus(rule: &str) {
    let kinds = ["bad", "harmless", "unclear", "missed"];
    let sizes = kinds.map(|kind| cases(rule, kind).len());
    assert!(
        sizes[0] > 0 && sizes[1] >= sizes[0],
        "{rule}: {} bad changes, but only {} harmless ones",
        sizes[0],
        sizes[1]
    );
    let all: Vec<(&str, PathBuf)> = kinds
        .iter()
        .flat_map(|kind| cases(rule, kind).into_iter().map(move |path| (*kind, path)))
        .collect();
    // Each case is a repository of its own, and most of the time is spent
    // waiting for git.
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let work = || {
            let mut wrong = Vec::new();
            while let Some((kind, path)) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                wrong.extend(judge(path, rule, kind));
            }
            wrong
        };
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(work)).collect();
        let results = workers
            .into_iter()
            .map(|w| w.join().expect("a case panicked"));
        results.flatten().collect()
    });
    assert!(wrong.is_empty(), "\n{}\n", wrong.join("\n"));
}

#[test]
fn weakened_test() {
    run_corpus("weakened-test");
}
