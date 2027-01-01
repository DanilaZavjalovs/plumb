//! Rule `weakened-test`: tests that exist at the base commit and can no
//! longer fail, or not as easily. So far for C# with xUnit, NUnit and MSTest.
//!
//! Each test of the base commit is looked up in the working copy, also in
//! other files and under another name, and the two are compared. New tests are
//! never reported: they cannot make anything weaker.

mod csharp;
mod pairs;

use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::{ChangeSet, Status};
use anyhow::Result;
use csharp::{File, Skip, Test};
use pairs::{pair, Place};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

const RULE: &str = "weakened-test";

pub struct WeakenedTests;

/// The files of one side by path.
type Files = BTreeMap<String, File>;

/// Both versions of a changed file, as far as they exist.
struct Versions {
    path: String,
    old: Option<String>,
    new: Option<String>,
}

/// Everything that is known about the C# files of a change.
#[derive(Default)]
struct Sides {
    old: Files,
    new: Files,
}

impl Rule for WeakenedTests {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out = Vec::new();
        let sides = read(changes, &mut out)?;
        assembly_skips(&sides, &mut out);

        let old = places(&sides.old);
        let new = places(&sides.new);
        let pairs = pair(&old, &new);
        // Said once for a class, not for each of its tests.
        let mut classes: BTreeMap<(&str, &str), (&Skip, usize)> = BTreeMap::new();
        for (before, after) in old.iter().zip(pairs) {
            let Some(after) = after else {
                continue;
            };
            match skipped(before.test, after) {
                Skipped::No => {}
                Skipped::Class(skip) => {
                    let class = (after.path, after.test.class.as_str());
                    classes.entry(class).or_insert((skip, 0)).1 += 1;
                }
                Skipped::Test(finding) => out.push(finding),
            }
        }
        for ((path, class), (skip, tests)) in classes {
            out.push(skipped_class(path, class, skip, tests));
        }
        Ok(out)
    }
}

/// Reads and parses the changed C# files that can have a test in them.
/// Nothing is parsed if no test can have been weakened.
fn read(changes: &ChangeSet, out: &mut Vec<Finding>) -> Result<Sides> {
    let paths = |status: fn(Status) -> bool| -> BTreeSet<&str> {
        let files = changes.files.iter().filter(|f| !f.repository);
        let files = files.filter(|f| status(f.status) && is_csharp(&f.path));
        files.map(|f| f.path.as_str()).collect()
    };
    let deleted = paths(|s| s == Status::Deleted);
    let added = paths(|s| s == Status::Added);
    let mut all = Vec::new();
    for path in paths(|_| true) {
        if path.contains(char::REPLACEMENT_CHARACTER) {
            out.push(unreadable(path));
            continue;
        }
        let old = changes.read_old(path)?;
        // `git rm --cached` leaves a file on disk: it is in both sets.
        let new = match deleted.contains(path) && !added.contains(path) {
            true => None,
            false => changes.read_new(path)?,
        };
        if old != new {
            let path = path.to_string();
            all.push(Versions { path, old, new });
        }
    }

    let wanted = |text: &Option<String>| text.as_deref().is_some_and(csharp::may_have_tests);
    let tested = all.iter().any(|v| wanted(&v.old));
    let in_assembly = |text: &String| text.contains("assembly") && may_skip(text);
    let wanted: Vec<(&str, &str, bool)> = all
        .iter()
        .flat_map(|v| {
            let is_old = tested && wanted(&v.old) || v.old.as_ref().is_some_and(in_assembly);
            let is_new = tested && wanted(&v.new) || v.new.as_ref().is_some_and(in_assembly);
            let old = v.old.as_ref().filter(|_| is_old).map(|t| (t, true));
            let new = v.new.as_ref().filter(|_| is_new).map(|t| (t, false));
            let both = old.into_iter().chain(new);
            both.map(|(text, is_old)| (v.path.as_str(), text.as_str(), is_old))
        })
        .collect();
    let texts: Vec<&str> = wanted.iter().map(|(_, text, _)| *text).collect();
    let mut sides = Sides::default();
    for ((path, _, is_old), file) in wanted.iter().zip(parse_all(&texts)?) {
        let side = match is_old {
            true => &mut sides.old,
            false => &mut sides.new,
        };
        side.insert(path.to_string(), file);
    }
    out.extend(all.iter().filter_map(|v| unparsed(v, &sides)));
    Ok(sides)
}

fn is_csharp(path: &str) -> bool {
    let extension = path.rsplit_once('.').map(|(_, e)| e);
    extension.is_some_and(|e| e.eq_ignore_ascii_case("cs"))
}

fn may_skip(text: &str) -> bool {
    text.contains("Ignore") || text.contains("Explicit")
}

/// Parses on all processors; the results are in the order of the texts.
fn parse_all(texts: &[&str]) -> Result<Vec<File>> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let work = || -> Vec<(usize, Result<File>)> {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(text) = texts.get(at) else {
                return done;
            };
            done.push((at, csharp::parse(text)));
        }
    };
    let mut all = std::thread::scope(|scope| {
        let others: Vec<_> = (1..threads.min(texts.len()))
            .map(|_| scope.spawn(work))
            .collect();
        let mut all = work();
        for other in others {
            let done = other.join();
            all.extend(done.unwrap_or_else(|panic| std::panic::resume_unwind(panic)));
        }
        all
    });
    all.sort_by_key(|(at, _)| *at);
    all.into_iter().map(|(_, file)| file).collect()
}

fn places(files: &Files) -> Vec<Place<'_>> {
    let all = files.iter().flat_map(|(path, file)| {
        let tests = file.tests.iter();
        tests.map(move |test| Place { path, test })
    });
    all.collect()
}

fn finding(
    code: &'static str,
    severity: Severity,
    path: &str,
    line: Option<u32>,
    subject: Option<String>,
    message: String,
) -> Finding {
    let file = path.to_string();
    Finding::new(RULE, code, severity, file, line, subject, message)
}

/// A name from the code. It is printed, and C# allows invisible characters in
/// names that change the direction of the text.
fn shown(name: &str) -> String {
    name.escape_debug().to_string()
}

fn unreadable(path: &str) -> Finding {
    finding(
        "weakened-test.unparsed",
        Severity::Warning,
        path,
        None,
        None,
        "the name of this file is not valid UTF-8, so plumb did not check whether its tests were weakened".to_string(),
    )
}

/// Says that the tests in a file were not checked.
fn unparsed(versions: &Versions, sides: &Sides) -> Option<Finding> {
    let broken = |files: &Files| files.get(&versions.path).and_then(|f| f.broken);
    // Without tests before there is nothing that can be weakened.
    let had_tests = versions.old.as_deref().is_some_and(csharp::may_have_tests);
    let (line, which) = match (broken(&sides.new), broken(&sides.old)) {
        _ if !had_tests => return None,
        (Some(broken), _) => (broken.line, "this file"),
        (None, Some(_)) => (None, "the version of this file in the base branch"),
        (None, None) => return None,
    };
    Some(finding(
        "weakened-test.unparsed",
        Severity::Warning,
        &versions.path,
        line,
        None,
        format!("plumb could not parse {which} as C#, so it did not check whether its tests were weakened"),
    ))
}

/// NUnit can skip all tests of a project at once.
fn assembly_skips(sides: &Sides, out: &mut Vec<Finding>) {
    let before = |path: &str| sides.old.get(path).is_some_and(|f| !f.assembly.is_empty());
    for (path, file) in &sides.new {
        let Some(skip) = file.assembly.first().filter(|_| !before(path)) else {
            continue;
        };
        out.push(finding(
            "weakened-test.skipped",
            Severity::Error,
            path,
            Some(skip.line),
            Some("assembly".to_string()),
            format!(
                "all tests of this project are now skipped: {} was added",
                skip.what
            ),
        ));
    }
}

enum Skipped<'a> {
    No,
    Test(Finding),
    /// By an attribute on its class.
    Class(&'a Skip),
}

/// Whether a test that did run does not do so any more.
fn skipped<'a>(before: &Test, after: Place<'a>) -> Skipped<'a> {
    let test = after.test;
    if before.off.is_some() {
        return Skipped::No;
    }
    let name = shown(&test.full_name());
    let report = |code, severity, skip: &Skip, subject: String, message: String| {
        let line = Some(skip.line);
        Skipped::Test(finding(
            code,
            severity,
            after.path,
            line,
            Some(subject),
            message,
        ))
    };
    if let Some(skip) = &test.off {
        if skip.on_class {
            return Skipped::Class(skip);
        }
        let message = format!(
            "test `{name}` is now skipped: {} was added",
            shown_skip(skip)
        );
        return report(
            "weakened-test.skipped",
            Severity::Error,
            skip,
            name,
            message,
        );
    }

    // A row that is skipped from the start is a new one.
    let ran: BTreeSet<&str> = {
        let rows = before.rows.iter().filter(|r| r.off.is_none());
        rows.map(|r| r.data.as_str()).collect()
    };
    let rows = test.rows.iter().filter(|r| ran.contains(r.data.as_str()));
    let skips: Vec<&Skip> = rows.filter_map(|r| r.off.as_ref()).collect();
    if let Some(skip) = skips.first() {
        let rows = match skips.len() {
            1 => "1 row of data is".to_string(),
            n => format!("{n} rows of data are"),
        };
        let message = format!(
            "test `{name}`: {rows} now skipped: {} was added",
            shown_skip(skip)
        );
        let subject = format!("{name}: data");
        return report(
            "weakened-test.skipped",
            Severity::Error,
            skip,
            subject,
            message,
        );
    }

    let mut known: Vec<&str> = before.conditions.iter().map(|s| s.what.as_str()).collect();
    let added = test.conditions.iter().find(|skip| {
        let same = known.iter().position(|what| *what == skip.what);
        same.map(|at| known.swap_remove(at)).is_none()
    });
    match added {
        Some(skip) if test.conditions.len() > before.conditions.len() => report(
            "weakened-test.skipped-conditionally",
            Severity::Warning,
            skip,
            name.clone(),
            format!(
                "test `{name}` can now be skipped: {} was added. plumb cannot tell when that happens",
                shown_skip(skip)
            ),
        ),
        _ => Skipped::No,
    }
}

fn shown_skip(skip: &Skip) -> String {
    shown(&skip.what)
}

fn skipped_class(path: &str, class: &str, skip: &Skip, tests: usize) -> Finding {
    let class = shown(class);
    let tests = match tests {
        1 => "its test is".to_string(),
        n => format!("its {n} tests are"),
    };
    finding(
        "weakened-test.skipped",
        Severity::Error,
        path,
        Some(skip.line),
        Some(class.clone()),
        format!(
            "class `{class}`: {tests} now skipped: {} was added",
            shown_skip(skip)
        ),
    )
}
