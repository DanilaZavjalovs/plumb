//! Rule `weakened-test`: tests that exist at the base commit and can no
//! longer fail, or not as easily. So far for C# with xUnit, NUnit and MSTest.
//!
//! Each test of the base commit is looked up in the working copy, also in
//! other files and under another name, and the two are compared. New tests are
//! never reported: they cannot make anything weaker.

mod assertions;
mod branches;
pub(super) mod csharp;
mod gained;
mod lost;
mod methods;
mod pairs;
mod read;
mod removed;
mod skipped;

use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::ChangeSet;
use anyhow::Result;
use csharp::Skip;
use gained::Gained;
use lost::Comparison;
use pairs::pair;
use read::{places, read};
use removed::removed;
use skipped::{assembly_skips, skipped, skipped_class, Skipped};
use std::collections::BTreeMap;

const RULE: &str = "weakened-test";

pub struct WeakenedTests;

impl Rule for WeakenedTests {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out = Vec::new();
        let sides = read(changes, &mut out)?;
        assembly_skips(&sides, &mut out);

        let old = places(&sides.old);
        let new = places(&sides.new);
        let mut pairs = pair(&old, &new);
        // What the test is about has another name now, or is gone.
        pairs.take_rewritten(&old, |place| {
            let is_test = sides.method(place).is_none();
            Ok(is_test
                && sides
                    .gone()?
                    .used_by(&place.test.words, place.test)
                    .is_some())
        })?;
        let mut gained = Gained::new(&old, &pairs);
        let mut checks = Comparison::new(&sides);
        // Said once for a class, not for each of its tests.
        let mut classes: BTreeMap<(&str, &str, bool), (&Skip, usize)> = BTreeMap::new();
        for (before, after) in old.iter().zip(&pairs.now) {
            let Some(after) = *after else {
                continue;
            };
            out.extend(checks.compare(before.test, after, &mut gained)?);
            match skipped(before.test, after) {
                Skipped::No => {}
                Skipped::Class { skip, always } => {
                    let class = (after.path, after.test.class.as_str(), always);
                    classes.entry(class).or_insert((skip, 0)).1 += 1;
                }
                Skipped::Test(finding) => out.push(finding),
            }
        }
        for ((path, class, always), (skip, tests)) in classes {
            out.push(skipped_class(path, class, skip, always, tests));
        }
        out.extend(checks.findings());
        let lost = (0..old.len()).filter(|i| pairs.now[*i].is_none());
        let lost = lost.map(|i| (old[i], pairs.instead[i]));
        out.extend(removed(lost, &mut gained, &sides)?);
        Ok(out)
    }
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

/// The first names, and how many more there are.
fn list(names: &[String]) -> String {
    const SHOWN: usize = 3;
    let first: Vec<String> = names.iter().take(SHOWN).map(|n| format!("`{n}`")).collect();
    match names.len().saturating_sub(SHOWN) {
        0 => first.join(", "),
        more => format!("{} and {more} more", first.join(", ")),
    }
}
