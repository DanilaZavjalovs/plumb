//! Tests that are not there any more.

use super::csharp::{hash, Declarations, Test};
use super::gained::Gained;
use super::pairs::Place;
use super::read::Sides;
use super::{finding, list, shown};
use crate::finding::{Finding, Severity};
use anyhow::Result;
use std::collections::BTreeMap;

/// What is known about a test that was not found again.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Fate {
    Gone,
    /// The method is still there.
    NotATest,
    /// Another test has more data, but does not look the same.
    MaybeMerged,
    /// It used this, and that is gone too.
    WithCode(String),
}

/// One finding for each file and fate.
pub fn removed<'a>(
    lost: impl Iterator<Item = Place<'a>>,
    gained: &mut Gained,
    sides: &Sides,
) -> Result<Vec<Finding>> {
    let mut all: BTreeMap<(&str, Fate), Vec<&Test>> = BTreeMap::new();
    let mut unsure = Vec::new();
    // First those that are found for certain, so that the rest cannot use up
    // the rows of data that belong to them.
    for place in lost {
        // A skipped test did not run anyway, and in a file that could not be
        // parsed the test may still be there. That was said already.
        let silent = place.test.off.is_some()
            || sides.unread.contains(&place.test.name)
            || sides.is_called(place)
            || sides.is_there(place)
            || gained.absorbs(place);
        if !silent {
            unsure.push(place);
        }
    }
    for place in unsure {
        let is_method = sides.method(place).is_some();
        let fate = match sides.gone()?.used_by(&place.test.words, place.test) {
            _ if is_method => Fate::NotATest,
            Some(name) => Fate::WithCode(name.to_string()),
            None if gained.may_absorb(place) => Fate::MaybeMerged,
            None => Fate::Gone,
        };
        all.entry((place.path, fate)).or_default().push(place.test);
    }
    let report = |((path, fate), tests): ((&str, Fate), Vec<&Test>)| {
        let line = match fate {
            Fate::NotATest => {
                let lines = tests.iter().map(|test| sides.method(Place { path, test }));
                lines.flatten().min()
            }
            _ => None,
        };
        describe(path, &fate, line, &tests)
    };
    Ok(all.into_iter().map(report).collect())
}

fn describe(path: &str, fate: &Fate, line: Option<u32>, tests: &[&Test]) -> Finding {
    let names: Vec<String> = tests.iter().map(|t| shown(&t.full_name())).collect();
    let (one, shown_names) = (names.len() == 1, list(&names));
    let was_removed = match one {
        true => format!("test {shown_names} was removed"),
        false => format!("{} tests were removed: {shown_names}", names.len()),
    };
    let (severity, message) = match fate {
        Fate::Gone => (Severity::Warning, was_removed),
        Fate::NotATest if one => (
            Severity::Warning,
            format!("{shown_names} is no longer marked as a test, so it does not run"),
        ),
        Fate::NotATest => (
            Severity::Warning,
            format!(
                "{} methods are no longer marked as tests, so they do not run: {shown_names}",
                names.len()
            ),
        ),
        Fate::MaybeMerged => (
            Severity::Warning,
            format!("{was_removed}. Another test here has more data now, so this may be a merge, but it does not look the same"),
        ),
        Fate::WithCode(code) => (
            Severity::Info,
            format!("{was_removed}. This change also removes `{}`, which was used there", shown(code)),
        ),
    };
    finding(
        "weakened-test.removed",
        severity,
        path,
        line,
        Some(names.join(", ")),
        message,
    )
}

/// Types and members that the change removes from the code.
pub struct Gone(Declarations);

impl Gone {
    pub fn new(names: Declarations) -> Self {
        Gone(names)
    }

    /// Something that the test used and that is gone, by the words of the
    /// test or of a part of it. A member counts only if its type is known to
    /// be meant: many have the same names.
    pub fn used_by(&self, words: &[u64], test: &Test) -> Option<&str> {
        let class = test.class.rsplit('.').next().unwrap_or_default();
        let has = |words: &[u64], name: &str| words.binary_search(&hash(name)).is_ok();
        let found = self.0.iter().find(|(owner, member)| {
            let about = class.starts_with(owner.as_str());
            match member {
                None => about || has(words, owner),
                Some(member) => has(words, member) && (about || has(&test.words, owner)),
            }
        });
        found.map(|(owner, member)| member.as_ref().unwrap_or(owner).as_str())
    }
}
