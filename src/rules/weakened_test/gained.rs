//! Tests that are new or check more than before. What is missing elsewhere may
//! just have been moved into them.

use super::csharp::Test;
use super::pairs::{common, Pairs, Place};
use std::collections::BTreeMap;

/// A removed test is the same as another one with more rows of data, or is
/// now a part of it, if at least this part of its names is in there.
const PART: f64 = 0.6;

struct Gain<'a> {
    path: &'a str,
    test: &'a Test,
    /// The assertions that were not there before, by their text.
    assertions: BTreeMap<u64, usize>,
    /// How many more rows of data there are. `usize::MAX` if nobody knows.
    rows: usize,
}

pub struct Gained<'a> {
    tests: Vec<Gain<'a>>,
    /// Which of them are in a file or in a class, by its name.
    near: BTreeMap<&'a str, Vec<usize>>,
}

impl<'a> Gained<'a> {
    pub fn new(old: &[Place<'a>], pairs: &Pairs<'a>) -> Self {
        let mut all = Gained {
            tests: Vec::new(),
            near: BTreeMap::new(),
        };
        for place in &pairs.new {
            all.add(None, *place);
        }
        for (before, after) in old.iter().zip(&pairs.now) {
            if let Some(after) = after {
                all.add(Some(before.test), *after);
            }
        }
        all
    }

    fn add(&mut self, before: Option<&Test>, after: Place<'a>) {
        let test = after.test;
        let mut assertions = texts(test);
        let before_rows = before.map_or(0, |b| b.rows.len().max(1));
        for (text, count) in before.map(texts).unwrap_or_default() {
            if let Some(now) = assertions.get_mut(&text) {
                *now = now.saturating_sub(count);
            }
        }
        let many = |t: &Test| t.rows.iter().any(|r| !r.single);
        let rows = match many(test) && !before.is_some_and(many) {
            true => usize::MAX,
            false => test.rows.len().saturating_sub(before_rows),
        };
        if rows == 0 && assertions.values().all(|n| *n == 0) {
            return;
        }
        for name in [after.path, &test.class] {
            self.near.entry(name).or_default().push(self.tests.len());
        }
        self.tests.push(Gain {
            path: after.path,
            test,
            assertions,
            rows,
        });
    }

    /// The tests in the same file and in the same class.
    fn near(&self, place: Place) -> Vec<usize> {
        let names = [place.path, &place.test.class];
        let all = names.iter().filter_map(|name| self.near.get(name));
        let mut all: Vec<usize> = all.flatten().copied().collect();
        all.sort_unstable();
        all.dedup();
        all
    }

    /// Looks for an assertion that is not in `place` any more in the tests
    /// around it. Each one is found once.
    pub fn take_assertion(&mut self, place: Place, text: u64) -> bool {
        let near = self.near(place);
        near.into_iter().any(|i| {
            let same = self.tests[i].assertions.get_mut(&text);
            same.filter(|n| **n > 0).map(|n| *n -= 1).is_some()
        })
    }

    /// Whether another test now does what this one did: it has all of its
    /// assertions, or it is the same with other data.
    pub fn absorbs(&mut self, lost: Place) -> bool {
        let (wanted, rows) = (texts(lost.test), lost.test.rows.len().max(1));
        for i in self.near(lost) {
            let gain = &mut self.tests[i];
            let names = (&lost.test.names, &gain.test.names);
            let part = common(names.0, names.1) as f64 / names.0.len().max(1) as f64;
            if part < PART {
                continue;
            }
            let has = |(text, count): (&u64, &usize)| gain.assertions.get(text) >= Some(count);
            if !wanted.is_empty() && wanted.iter().all(has) {
                for (text, count) in &wanted {
                    *gain.assertions.entry(*text).or_default() -= count;
                }
                return true;
            }
            if gain.take_rows(rows) {
                return true;
            }
        }
        false
    }

    /// Whether another test in the file has rows of data that may stand for
    /// this one.
    pub fn may_absorb(&mut self, lost: Place) -> bool {
        let rows = lost.test.rows.len().max(1);
        for i in self.near(lost) {
            let gain = &mut self.tests[i];
            if gain.path == lost.path && gain.take_rows(rows) {
                return true;
            }
        }
        false
    }
}

impl Gain<'_> {
    fn take_rows(&mut self, rows: usize) -> bool {
        let enough = self.rows >= rows;
        if enough && self.rows != usize::MAX {
            self.rows -= rows;
        }
        enough
    }
}

/// The assertions of a test by their text.
pub fn texts(test: &Test) -> BTreeMap<u64, usize> {
    let mut all = BTreeMap::new();
    for assertion in &test.checks.assertions {
        *all.entry(assertion.text).or_default() += 1;
    }
    all
}
