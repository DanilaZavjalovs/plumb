//! Tests that do not run any more, or not always.

use super::csharp::{Skip, Test};
use super::pairs::Place;
use super::read::Sides;
use super::{finding, shown};
use crate::finding::{Finding, Severity};
use std::collections::BTreeSet;

/// NUnit can skip all tests of a project at once.
pub fn assembly_skips(sides: &Sides, out: &mut Vec<Finding>) {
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

pub enum Skipped<'a> {
    No,
    Test(Finding),
    /// By an attribute on its class.
    Class(&'a Skip),
}

/// Whether a test that did run does not do so any more.
pub fn skipped<'a>(before: &Test, after: Place<'a>) -> Skipped<'a> {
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

pub fn skipped_class(path: &str, class: &str, skip: &Skip, tests: usize) -> Finding {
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
