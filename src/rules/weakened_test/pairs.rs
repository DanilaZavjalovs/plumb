//! Finds each test of the base commit in the working copy, also if it was
//! moved or renamed.

use super::csharp::Test;
use anyhow::Result;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A test and the file it is in.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub path: &'a str,
    pub test: &'a Test,
}

/// A test with another name or in another class is the same one if at least
/// this part of their words is the same.
const SAME_BODY: f64 = 0.75;

/// The same for a test that has kept its name but not its file or class, and
/// for one that has kept only its place.
const SAME_NAME: f64 = 0.5;

pub struct Pairs<'a> {
    /// For each old test the one that it has become, if there is one. No new
    /// test is in it twice.
    pub now: Vec<Option<Place<'a>>>,
    /// The tests that were not there before.
    pub new: Vec<Place<'a>>,
    /// For each old test without a successor the new one that stands at its
    /// place and is partly the same. It may be the old one, rewritten under
    /// another name.
    pub instead: Vec<Option<Place<'a>>>,
}

impl<'a> Pairs<'a> {
    /// Takes the test at the same place for the old one where there is a
    /// reason to rewrite it.
    pub fn take_rewritten(
        &mut self,
        old: &[Place<'a>],
        has_reason: impl Fn(Place<'a>) -> Result<bool>,
    ) -> Result<()> {
        for (i, place) in old.iter().enumerate() {
            let Some(now) = self.instead[i] else {
                continue;
            };
            if has_reason(*place)? {
                self.now[i] = self.instead[i].take();
                self.new.retain(|new| !std::ptr::eq(new.test, now.test));
            }
        }
        Ok(())
    }
}

/// Looks up each old test among the new ones.
pub fn pair<'a>(old: &[Place<'a>], new: &[Place<'a>]) -> Pairs<'a> {
    let mut pairs: Vec<Option<usize>> = vec![None; old.len()];
    let mut free: BTreeSet<usize> = (0..new.len()).collect();

    // Several tests can have the same name and parameters, each in another
    // branch of `#if`. Those that are alike belong together.
    let mut same: BTreeMap<_, (Vec<usize>, Vec<usize>)> = BTreeMap::new();
    let key = |place: &Place<'a>| {
        let test = place.test;
        (place.path, &test.class, &test.name, &test.parameters)
    };
    for (i, place) in old.iter().enumerate() {
        same.entry(key(place)).or_default().0.push(i);
    }
    for (at, place) in new.iter().enumerate() {
        same.entry(key(place)).or_default().1.push(at);
    }
    let several = same.values().filter(|(a, b)| a.len().max(b.len()) > 1);
    let candidates = several.flat_map(|(a, b)| {
        let all = a.iter().flat_map(|i| b.iter().map(move |at| (*i, *at)));
        all.filter_map(|(i, at)| rate(old, new, i, at, 0.0))
    });
    choose(candidates.collect(), &mut pairs, &mut free);

    // At the same place: overloads first, then whatever has the name.
    for with_parameters in [true, false] {
        let key = |place: &Place<'a>| {
            let Test {
                class,
                name,
                parameters,
                ..
            } = place.test;
            let parameters = if with_parameters { parameters } else { "" };
            (place.path, class.as_str(), name.as_str(), parameters)
        };
        let mut places: BTreeMap<_, Vec<usize>> = BTreeMap::new();
        for at in free.iter().rev() {
            places.entry(key(&new[*at])).or_default().push(*at);
        }
        for (place, found) in old.iter().zip(&mut pairs).filter(|(_, f)| f.is_none()) {
            *found = places.get_mut(&key(place)).and_then(Vec::pop);
            found.inspect(|at| _ = free.remove(at));
        }
    }

    // Elsewhere: by name, then by what the test does.
    let lost = |pairs: &[Option<usize>]| -> Vec<usize> {
        (0..old.len()).filter(|i| pairs[*i].is_none()).collect()
    };
    let mut names: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for at in &free {
        names.entry(&new[*at].test.name).or_default().push(*at);
    }
    let mut candidates = Vec::new();
    for i in lost(&pairs) {
        for at in names.get(old[i].test.name.as_str()).into_iter().flatten() {
            candidates.extend(rate(old, new, i, *at, SAME_NAME));
        }
    }
    choose(candidates, &mut pairs, &mut free);
    let mut candidates = Vec::new();
    let index = Index::new(free.iter().map(|at| (*at, &new[*at].test.words[..])));
    for i in lost(&pairs) {
        for at in index.similar(&old[i].test.words, SAME_BODY) {
            candidates.extend(rate(old, new, i, at, SAME_BODY));
        }
    }
    choose(candidates, &mut pairs, &mut free);

    let mut instead = vec![None; old.len()];
    let mut candidates = Vec::new();
    for (lost, found) in same_gaps(old, new, &pairs, &free) {
        let index = Index::new(found.iter().map(|at| (*at, &new[*at].test.words[..])));
        for i in lost {
            for at in index.similar(&old[i].test.words, SAME_NAME) {
                candidates.extend(rate(old, new, i, at, SAME_NAME));
            }
        }
    }
    choose(candidates, &mut instead, &mut free.clone());
    let places = |all: Vec<Option<usize>>| all.into_iter().map(|at| at.map(|at| new[at])).collect();
    Pairs {
        now: places(pairs),
        new: free.into_iter().map(|at| new[at]).collect(),
        instead: places(instead),
    }
}

/// The old tests without a successor and the new tests that are between the
/// same two tests of a class.
fn same_gaps(
    old: &[Place],
    new: &[Place],
    pairs: &[Option<usize>],
    free: &BTreeSet<usize>,
) -> Vec<(Vec<usize>, Vec<usize>)> {
    // What is known in a class, in the order of the text: a test that is there
    // before and after the change, by its number in `new`, or one that is not.
    type Known = Result<usize, usize>;
    fn classes<'a>(
        all: &[Place<'a>],
        known: impl Fn(usize) -> Option<Known>,
    ) -> BTreeMap<(&'a str, &'a str), Vec<Known>> {
        let mut classes: BTreeMap<_, Vec<(u32, Known)>> = BTreeMap::new();
        for (i, Place { path, test }) in all.iter().enumerate() {
            let class = classes.entry((*path, test.class.as_str())).or_default();
            class.extend(known(i).map(|known| (test.line, known)));
        }
        let sorted = classes.into_iter().map(|(class, mut tests)| {
            tests.sort_by_key(|(line, _)| *line);
            (class, tests.into_iter().map(|(_, known)| known).collect())
        });
        sorted.collect()
    }
    /// The tests without a counterpart, by the ones before and after them.
    fn gaps(tests: &[Known]) -> BTreeMap<(Option<usize>, Option<usize>), Vec<usize>> {
        let mut gaps = BTreeMap::new();
        let mut before = None;
        let mut here = Vec::new();
        for test in tests.iter().map(Some).chain([None]) {
            if let Some(Err(alone)) = test {
                here.push(*alone);
                continue;
            }
            let after = test.and_then(|test| test.ok());
            gaps.insert((before, after), std::mem::take(&mut here));
            before = after;
        }
        gaps
    }
    let is_same_class = |a: &Place, b: &Place| a.path == b.path && a.test.class == b.test.class;
    let before = classes(old, |i| match pairs[i] {
        // One that was moved to another class says nothing about this place.
        Some(at) => is_same_class(&old[i], &new[at]).then_some(Ok(at)),
        None => Some(Err(i)),
    });
    let after = classes(new, |at| {
        Some(if free.contains(&at) { Err(at) } else { Ok(at) })
    });
    let mut same = Vec::new();
    for (class, tests) in &before {
        let Some(now) = after.get(class) else {
            continue;
        };
        let mut now = gaps(now);
        for (gap, lost) in gaps(tests) {
            let found = now.remove(&gap).unwrap_or_default();
            if !lost.is_empty() && !found.is_empty() {
                same.push((lost, found));
            }
        }
    }
    same
}

/// The tests that each word is in. Without it, replacing some thousand tests
/// takes many seconds, because each one is compared with all others.
struct Index(HashMap<u64, Vec<usize>>);

impl Index {
    fn new<'w>(tests: impl Iterator<Item = (usize, &'w [u64])>) -> Self {
        let mut index: HashMap<u64, Vec<usize>> = HashMap::new();
        for (at, words) in tests {
            for same in words.chunk_by(|a, b| a == b) {
                index.entry(same[0]).or_default().push(at);
            }
        }
        Index(index)
    }

    /// All tests that can have at least `least` in common with these words,
    /// and some that do not.
    fn similar(&self, words: &[u64], least: f64) -> BTreeSet<usize> {
        // `alike` is 2 * common / (a + b), and b is not less than what is in
        // common. So at least this many words of `a` are in both:
        let common = (least * words.len() as f64 / (2.0 - least)).ceil() as usize;
        // Without so many of its words there is at least one of them left.
        // The rare ones are in few tests.
        let enough = (words.len() + 1).saturating_sub(common.max(1));
        let tests = |word: &u64| self.0.get(word).map_or(&[][..], Vec::as_slice);
        let mut groups: Vec<&[u64]> = words.chunk_by(|a, b| a == b).collect();
        groups.sort_by_key(|same| (tests(&same[0]).len(), same[0]));
        let mut found = BTreeSet::new();
        let mut seen = 0;
        for same in groups {
            if seen >= enough {
                break;
            }
            found.extend(tests(&same[0]));
            seen += same.len();
        }
        found
    }
}

struct Candidate {
    alike: f64,
    /// Whether the class has the same name.
    class: bool,
    old: usize,
    new: usize,
}

fn rate(old: &[Place], new: &[Place], i: usize, at: usize, least: f64) -> Option<Candidate> {
    let (before, after) = (old[i].test, new[at].test);
    let alike = alike(&before.words, &after.words, least)?;
    Some(Candidate {
        alike,
        class: before.class == after.class,
        old: i,
        new: at,
    })
}

/// Takes the best candidates first. Equal ones go by their order, so the
/// result is always the same.
fn choose(mut all: Vec<Candidate>, pairs: &mut [Option<usize>], free: &mut BTreeSet<usize>) {
    all.sort_by(|a, b| {
        let better = b.alike.total_cmp(&a.alike).then(b.class.cmp(&a.class));
        better.then((a.old, a.new).cmp(&(b.old, b.new)))
    });
    for Candidate { old, new, .. } in all {
        if pairs[old].is_none() && free.remove(&new) {
            pairs[old] = Some(new);
        }
    }
}

/// The part of the words that two bodies have in common, if it is at least
/// `least`. The words are sorted. Two empty bodies say nothing.
fn alike(a: &[u64], b: &[u64], least: f64) -> Option<f64> {
    let all = (a.len() + b.len()) as f64;
    // Most pairs are too different in size to look at them.
    if a.is_empty() || b.is_empty() || 2.0 * a.len().min(b.len()) as f64 / all < least {
        return None;
    }
    let part = 2.0 * common(a, b) as f64 / all;
    (part >= least).then_some(part)
}

/// How many words two sorted lists have in common.
pub fn common(a: &[u64], b: &[u64]) -> usize {
    let (mut i, mut j, mut same) = (0, 0, 0);
    while let (Some(x), Some(y)) = (a.get(i), b.get(j)) {
        same += usize::from(x == y);
        i += usize::from(x <= y);
        j += usize::from(y <= x);
    }
    same
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test(class: &str, name: &str, parameters: &str, words: &[u64]) -> Test {
        Test {
            class: class.to_string(),
            name: name.to_string(),
            parameters: parameters.to_string(),
            line: 1,
            words: words.to_vec(),
            names: words.to_vec(),
            off: None,
            conditions: Vec::new(),
            rows: Vec::new(),
            checks: Default::default(),
        }
    }

    /// Where each old test went, as `path:class.name(parameters)`.
    fn pairs(old: &[(&str, Test)], new: &[(&str, Test)]) -> Vec<String> {
        fn places<'a>(all: &'a [(&'a str, Test)]) -> Vec<Place<'a>> {
            let places = all.iter().map(|(path, test)| Place { path, test });
            places.collect()
        }
        let found = pair(&places(old), &places(new)).now.into_iter();
        found
            .map(|place| match place {
                None => "-".to_string(),
                Some(Place { path, test }) => {
                    format!("{path}:{}{}", test.full_name(), test.parameters)
                }
            })
            .collect()
    }

    #[test]
    fn a_test_at_the_same_place_is_the_same_test() {
        let old = [("a", test("C", "M", "()", &[1, 2, 3]))];
        let new = [
            ("a", test("C", "N", "()", &[1, 2, 3])),
            ("a", test("C", "M", "(intx)", &[7, 8, 9])),
        ];
        assert_eq!(pairs(&old, &new), ["a:C.M(intx)"]);
    }

    #[test]
    fn overloads_are_told_apart() {
        let old = [
            ("a", test("C", "M", "(intx)", &[1])),
            ("a", test("C", "M", "()", &[1])),
        ];
        let new = [
            ("a", test("C", "M", "()", &[1])),
            ("a", test("C", "M", "(intx)", &[1])),
        ];
        assert_eq!(pairs(&old, &new), ["a:C.M(intx)", "a:C.M()"]);
    }

    #[test]
    fn a_moved_test_needs_half_of_its_words() {
        let old = [("a", test("C", "M", "()", &[1, 2, 3, 4]))];
        let moved = |words: &[u64]| pairs(&old, &[("b", test("D", "M", "()", words))]);
        assert_eq!(moved(&[1, 2, 8, 9]), ["b:D.M()"]);
        assert_eq!(moved(&[1, 7, 8, 9]), ["-"]);
    }

    #[test]
    fn a_renamed_test_needs_three_quarters() {
        let old = [("a", test("C", "M", "()", &[1, 2, 3, 4]))];
        let renamed = |words: &[u64]| pairs(&old, &[("a", test("C", "N", "()", words))]);
        assert_eq!(renamed(&[1, 2, 3, 9]), ["a:C.N()"]);
        assert_eq!(renamed(&[1, 2, 8, 9]), ["-"]);
        assert_eq!(
            pairs(&[("a", test("C", "M", "()", &[]))], &new_empty()),
            ["-"]
        );
    }

    fn new_empty() -> [(&'static str, Test); 1] {
        [("a", test("C", "N", "()", &[]))]
    }

    #[test]
    fn the_best_match_wins_and_is_used_once() {
        let old = [
            ("a", test("C", "A", "()", &[1, 2, 3, 4])),
            ("a", test("C", "B", "()", &[1, 2, 3, 5])),
        ];
        let new = [("a", test("C", "N", "()", &[1, 2, 3, 5]))];
        assert_eq!(pairs(&old, &new), ["-", "a:C.N()"]);
    }

    #[test]
    fn counts_common_words() {
        assert_eq!(common(&[1, 1, 2, 5], &[1, 2, 2, 5]), 3);
        assert_eq!(common(&[], &[1]), 0);
    }

    #[test]
    fn the_index_loses_no_similar_test() {
        // Numbers that look random, but are the same in every run.
        let mut state = 7u64;
        let mut next = |below: u64| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) % below
        };
        let mut all: Vec<Vec<u64>> = Vec::new();
        for i in 0..400 {
            let mut words: Vec<u64> = match i % 4 {
                // Much the same as an earlier one.
                1.. if i > 4 => {
                    let mut words = all[next(i) as usize].clone();
                    for _ in 0..next(5) {
                        words.push(next(30));
                    }
                    let gone = next(5) as usize;
                    words.drain(..gone.min(words.len()));
                    words
                }
                _ => (0..next(25)).map(|_| next(30)).collect(),
            };
            words.sort_unstable();
            all.push(words);
        }
        let index = Index::new(all.iter().enumerate().map(|(at, words)| (at, &words[..])));
        for least in [0.3, SAME_NAME, SAME_BODY, 1.0] {
            let mut similar = 0;
            for words in &all {
                let found = index.similar(words, least);
                for (at, other) in all.iter().enumerate() {
                    if alike(words, other, least).is_some() {
                        similar += 1;
                        assert!(found.contains(&at), "{words:?} {other:?} {least}");
                    }
                }
            }
            assert!(similar > 300, "{least}: {similar}");
        }
    }
}
