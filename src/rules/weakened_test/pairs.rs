//! Finds each test of the base commit in the working copy, also if it was
//! moved or renamed.

use super::csharp::Test;
use std::collections::{BTreeMap, BTreeSet};

/// A test and the file it is in.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub path: &'a str,
    pub test: &'a Test,
}

/// A test with another name or in another class is the same one if at least
/// this part of their words is the same.
const SAME_BODY: f64 = 0.75;

/// The same for a test that has kept its name but not its file or class.
const SAME_NAME: f64 = 0.5;

pub struct Pairs<'a> {
    /// For each old test the one that it has become, if there is one. No new
    /// test is in it twice.
    pub now: Vec<Option<Place<'a>>>,
    /// The tests that were not there before.
    pub new: Vec<Place<'a>>,
}

/// Looks up each old test among the new ones.
pub fn pair<'a>(old: &[Place<'a>], new: &[Place<'a>]) -> Pairs<'a> {
    let mut pairs: Vec<Option<usize>> = vec![None; old.len()];
    let mut free: BTreeSet<usize> = (0..new.len()).collect();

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
    for i in lost(&pairs) {
        for at in &free {
            candidates.extend(rate(old, new, i, *at, SAME_BODY));
        }
    }
    choose(candidates, &mut pairs, &mut free);
    Pairs {
        now: pairs.into_iter().map(|at| at.map(|at| new[at])).collect(),
        new: free.into_iter().map(|at| new[at]).collect(),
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
}
