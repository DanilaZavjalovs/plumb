//! Tests with fewer assertions than before, or with assertions that cannot
//! fail.

use super::csharp::Test;
use super::pairs::Place;
use super::{finding, list, shown};
use crate::finding::{Finding, Severity};
use std::collections::BTreeMap;

/// How many assertions a test has, compared with before.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Loss {
    /// None is left.
    All,
    /// None is left that plumb can see, but the test now calls something that
    /// it does not know.
    Unclear,
    Some,
}

/// Compares the assertions of the tests.
pub struct Comparison<'a> {
    /// The assertions of new tests by their text. What was moved there when a
    /// test was split is not lost.
    elsewhere: BTreeMap<u64, usize>,
    /// The tests with fewer assertions, by file.
    lost: BTreeMap<(&'a str, Loss), Vec<(&'a Test, usize)>>,
}

impl<'a> Comparison<'a> {
    pub fn new(added: &[Place<'a>]) -> Self {
        let mut elsewhere = BTreeMap::new();
        for assertion in added.iter().flat_map(|p| &p.test.checks.assertions) {
            *elsewhere.entry(assertion.text).or_default() += 1;
        }
        Comparison {
            elsewhere,
            lost: BTreeMap::new(),
        }
    }

    /// Notes a test that checks less than before. Gives a finding if that is
    /// because an assertion can hardly fail any more.
    pub fn compare(&mut self, before: &Test, after: Place<'a>) -> Option<Finding> {
        let test = after.test;
        if before.off.is_some() || test.off.is_some() {
            // That it is skipped says more.
            return None;
        }
        let (old, new) = (&before.checks, &test.checks);
        let (had, has) = (old.count(), new.count());
        if has >= had {
            return None;
        }
        if new.trivial.len() > old.trivial.len() {
            return Some(always_true(before, after));
        }
        if has + self.moved(before, test) >= had || more_data(before, test) {
            return None;
        }
        let calls_unknown = new.unknown.difference(&old.unknown).next().is_some();
        let loss = match has {
            0 if calls_unknown => Loss::Unclear,
            0 => Loss::All,
            // Rewritten with another library, or moved into a function.
            _ if calls_unknown || new.libraries().is_disjoint(&old.libraries()) => return None,
            _ => Loss::Some,
        };
        let same = self.lost.entry((after.path, loss)).or_default();
        same.push((test, had));
        None
    }

    /// How many of the assertions that are gone are now in new tests.
    fn moved(&mut self, before: &Test, after: &Test) -> usize {
        let mut here: BTreeMap<u64, usize> = BTreeMap::new();
        for assertion in &after.checks.assertions {
            *here.entry(assertion.text).or_default() += 1;
        }
        let take = |from: &mut BTreeMap<u64, usize>, text: u64| match from.get_mut(&text) {
            Some(n) if *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        };
        let gone = before.checks.assertions.iter();
        let gone = gone.filter(|a| !take(&mut here, a.text));
        let moved = gone.filter(|a| take(&mut self.elsewhere, a.text));
        moved.map(|a| a.count).sum()
    }

    pub fn findings(self) -> Vec<Finding> {
        let all = self.lost.into_iter();
        all.map(|((path, loss), tests)| lost(path, loss, &tests))
            .collect()
    }
}

/// Whether the test runs so much more often that it checks as much as before:
/// several assertions became one with several rows of data.
fn more_data(before: &Test, after: &Test) -> bool {
    let unknown = |test: &Test| test.rows.iter().any(|r| !r.single);
    if unknown(after) && !unknown(before) {
        return after.checks.count() > 0;
    }
    let total = |test: &Test| test.checks.count().saturating_mul(test.rows.len().max(1));
    total(after) >= total(before)
}

fn always_true(before: &Test, after: Place) -> Finding {
    let (old, new) = (&before.checks, &after.test.checks);
    // The first one that was not there before.
    let mut known: Vec<&str> = old.trivial.iter().map(|t| t.what.as_str()).collect();
    let added = new.trivial.iter().find(|t| {
        let same = known.iter().position(|what| *what == t.what);
        same.map(|at| known.swap_remove(at)).is_none()
    });
    let trivial = added.unwrap_or(&new.trivial[0]);
    let name = shown(&after.test.full_name());
    let (severity, effect) = match trivial.certain {
        true => (Severity::Error, "cannot fail"),
        false => (Severity::Warning, "can hardly fail"),
    };
    finding(
        "weakened-test.always-true",
        severity,
        after.path,
        Some(trivial.line),
        Some(name.clone()),
        format!(
            "test `{name}`: {}, so it {effect} (assertions that can: {} before, {} now)",
            shown(&trivial.what),
            old.count(),
            new.count()
        ),
    )
}

/// One finding for the tests of a file that have lost assertions.
fn lost(path: &str, loss: Loss, tests: &[(&Test, usize)]) -> Finding {
    let names: Vec<String> = tests.iter().map(|(t, _)| shown(&t.full_name())).collect();
    let (code, severity) = match loss {
        Loss::All => ("weakened-test.no-assertions", Severity::Warning),
        Loss::Unclear => ("weakened-test.no-assertions", Severity::Info),
        Loss::Some => ("weakened-test.fewer-assertions", Severity::Info),
    };
    let subject = match tests {
        [(test, had)] => {
            let has = test.checks.count();
            let result = match loss {
                Loss::All | Loss::Unclear => "has no assertion left that plumb recognizes",
                Loss::Some => "has fewer assertions",
            };
            format!("test {} {result}: {had} before, {has} now", list(&names))
        }
        _ => {
            let result = match loss {
                Loss::All | Loss::Unclear => "have no assertion left that plumb recognizes",
                Loss::Some => "have fewer assertions",
            };
            format!("{} tests {result}: {}", tests.len(), list(&names))
        }
    };
    let note = match loss {
        Loss::Unclear => ". A function is called instead that plumb does not know",
        Loss::All | Loss::Some => "",
    };
    finding(
        code,
        severity,
        path,
        tests.iter().map(|(t, _)| t.line).min(),
        Some(names.join(", ")),
        format!("{subject}{note}"),
    )
}
