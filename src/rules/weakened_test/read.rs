//! Reads and parses the C# files of a change.

use super::branches::Unread;
use super::csharp::{self, File, Test};
use super::finding;
use super::pairs::Place;
use super::removed::Gone;
use crate::finding::{Finding, Severity};
use crate::git::{ChangeSet, Status};
use anyhow::Result;
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};

/// The files of one side by path.
pub type Files = BTreeMap<String, File>;

/// Both versions of a changed file, as far as they exist.
struct Versions {
    path: String,
    old: Option<String>,
    new: Option<String>,
}

/// Everything that is known about the C# files of a change.
#[derive(Default)]
pub struct Sides {
    pub old: Files,
    pub new: Files,
    /// The words in the files that could not be parsed, or not as a whole.
    pub unread: BTreeSet<String>,
    versions: Vec<Versions>,
    gone: OnceCell<Gone>,
}

impl Sides {
    /// The method that a test has become, and the line it is in.
    pub fn method(&self, lost: Place) -> Option<u32> {
        let name = (lost.test.class.clone(), lost.test.name.clone());
        self.new.get(lost.path)?.methods.get(&name).copied()
    }

    /// Whether a test has become a method that other tests use.
    pub fn is_called(&self, lost: Place) -> bool {
        let name = (lost.test.class.clone(), lost.test.name.clone());
        let file = self.new.get(lost.path);
        let file = file.filter(|f| f.methods.contains_key(&name));
        file.is_some_and(|f| f.tests.iter().any(|t| t.checks.called.contains(&name)))
    }

    /// Whether there is still a test with this name. Then only one of several
    /// versions is gone, each in another branch of `#if`.
    pub fn is_there(&self, lost: Place) -> bool {
        let same = |test: &Test| {
            let Test {
                class,
                name,
                parameters,
                ..
            } = lost.test;
            (&test.class, &test.name, &test.parameters) == (class, name, parameters)
        };
        let file = self.new.get(lost.path);
        file.is_some_and(|file| file.tests.iter().any(same))
    }

    /// What the change removes from the code. Most changes do not need this,
    /// and the code can be much more than the tests.
    pub fn gone(&self) -> Result<&Gone> {
        if let Some(gone) = self.gone.get() {
            return Ok(gone);
        }
        let code = self.versions.iter().filter(|v| !is_test_path(&v.path));
        let code: Vec<&Versions> = code.collect();
        let old: Vec<&str> = code
            .iter()
            .map(|v| v.old.as_deref().unwrap_or(""))
            .collect();
        let new: Vec<&str> = code
            .iter()
            .map(|v| v.new.as_deref().unwrap_or(""))
            .collect();
        let old = in_parallel(&old, csharp::declarations)?;
        let new = in_parallel(&new, csharp::declarations)?;
        let left: BTreeSet<_> = new.iter().flatten().flatten().collect();
        // Of a file that cannot be parsed nobody knows what is left.
        let both = old.iter().zip(&new).filter(|(_, new)| new.is_some());
        let gone = both.flat_map(|(old, _)| old.iter().flatten());
        let gone: BTreeSet<_> = gone.filter(|name| !left.contains(name)).cloned().collect();
        Ok(self.gone.get_or_init(|| Gone::new(gone)))
    }
}

/// Whether a file belongs to the tests by its name or folder: `test` is a word
/// of its own in it, as in `Shop.UnitTests/Helpers.cs`.
fn is_test_path(path: &str) -> bool {
    let mut word = String::new();
    let mut is_test = false;
    let mut previous = ' ';
    for c in path.chars().chain(['/']) {
        let starts = c.is_uppercase() && previous.is_lowercase() || !c.is_alphanumeric();
        if starts {
            let known = ["test", "tests", "testing", "unittests", "spec", "specs"];
            is_test |= known.contains(&word.to_lowercase().as_str());
            word.clear();
        }
        word.extend(c.is_alphanumeric().then_some(c));
        previous = c;
    }
    is_test
}

/// Reads and parses the changed C# files that can have a test in them.
/// Nothing is parsed if no test can have been weakened.
pub fn read(changes: &ChangeSet, out: &mut Vec<Finding>) -> Result<Sides> {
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
            // Without any attribute left the methods can still be there.
            let is_new = tested && (wanted(&v.new) || wanted(&v.old))
                || v.new.as_ref().is_some_and(in_assembly);
            let old = v.old.as_ref().filter(|_| is_old).map(|t| (t, true));
            let new = v.new.as_ref().filter(|_| is_new).map(|t| (t, false));
            let both = old.into_iter().chain(new);
            both.map(|(text, is_old)| (v.path.as_str(), text.as_str(), is_old))
        })
        .collect();
    let texts: Vec<&str> = wanted.iter().map(|(_, text, _)| *text).collect();
    let mut sides = Sides::default();
    for ((path, text, is_old), file) in wanted.iter().zip(in_parallel(&texts, csharp::parse)?) {
        if !is_old {
            let whole = file.broken.map(|_| *text);
            let parts = file.unread.iter().map(|u| u.text.as_str());
            for text in whole.into_iter().chain(parts) {
                let words = text.split(|c: char| !c.is_alphanumeric() && c != '_');
                sides.unread.extend(words.map(String::from));
            }
        }
        let side = match is_old {
            true => &mut sides.old,
            false => &mut sides.new,
        };
        side.insert(path.to_string(), file);
    }
    out.extend(all.iter().filter_map(|v| unparsed(v, &sides)));
    sides.versions = all;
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
fn in_parallel<T: Send>(texts: &[&str], parse: fn(&str) -> Result<T>) -> Result<Vec<T>> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let work = || -> Vec<(usize, Result<T>)> {
        let mut done = Vec::new();
        loop {
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(text) = texts.get(at) else {
                return done;
            };
            done.push((at, parse(text)));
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

pub fn places(files: &Files) -> Vec<Place<'_>> {
    let all = files.iter().flat_map(|(path, file)| {
        let tests = file.tests.iter();
        tests.map(move |test| Place { path, test })
    });
    all.collect()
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

/// Says that the tests in a file were not checked, or not all of them.
fn unparsed(versions: &Versions, sides: &Sides) -> Option<Finding> {
    // Without tests before there is nothing that can be weakened.
    if !versions.old.as_deref().is_some_and(csharp::may_have_tests) {
        return None;
    }
    let old = sides.old.get(&versions.path);
    let new = sides.new.get(&versions.path);
    let broken = |file: Option<&File>| file.and_then(|f| f.broken);
    const THIS: &str = "this file";
    const BASE: &str = "the version of this file in the base branch";
    let whole = |which: &str| {
        format!("plumb could not parse {which} as C#, so it did not check whether its tests were weakened")
    };
    let part = |which: &str| {
        format!("plumb could not read all branches of `#if` in {which} together, so it did not check a part that has changed")
    };
    let (line, message) = if let Some(broken) = broken(new) {
        (broken.line, whole(THIS))
    } else if broken(old).is_some() {
        (None, whole(BASE))
    } else if let Some(line) = changed(new, old) {
        (Some(line), part(THIS))
    } else if changed(old, new).is_some() {
        (None, part(BASE))
    } else {
        return None;
    };
    Some(finding(
        "weakened-test.unparsed",
        Severity::Warning,
        &versions.path,
        line,
        None,
        message,
    ))
}

/// The line of a part that was not read, is not the same in the other version
/// and can have something to do with tests.
fn changed(file: Option<&File>, other: Option<&File>) -> Option<u32> {
    let unread = |file: Option<&'_ File>| -> Vec<Unread> {
        file.map(|f| f.unread.clone()).unwrap_or_default()
    };
    let others = unread(other);
    let same = |part: &Unread| others.iter().any(|o| o.text == part.text);
    let mut all = unread(file).into_iter();
    all.find(|part| !same(part) && csharp::may_matter(&part.text))
        .map(|part| part.line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_files_of_tests() {
        for path in [
            "tests/A.cs",
            "src/Shop.Tests/A.cs",
            "src/Shop.UnitTests/Helpers.cs",
            "src/PriceTest.cs",
            "Shop_Specs/A.cs",
            "testing/A.cs",
        ] {
            assert!(is_test_path(path), "{path}");
        }
        for path in [
            "src/Contest.cs",
            "src/Latest/A.cs",
            "src/Attestation.cs",
            "A.cs",
        ] {
            assert!(!is_test_path(path), "{path}");
        }
    }

    #[test]
    fn results_are_in_the_order_of_the_texts() {
        let texts: Vec<String> = (0..500).map(|i| i.to_string()).collect();
        let texts: Vec<&str> = texts.iter().map(String::as_str).collect();
        let parsed = in_parallel(&texts, |text| Ok(text.parse::<usize>()?)).unwrap();
        assert!(parsed.into_iter().eq(0..500));
        assert!(in_parallel(&["1", "x"], |text| Ok(text.parse::<usize>()?)).is_err());
        assert!(in_parallel(&[], |_| Ok(0)).unwrap().is_empty());
    }

    #[test]
    fn a_member_is_only_gone_if_its_type_is_meant() {
        let text = "
            namespace N { public class Price { public int Value => 1; int a, b; event E C; } }
            public record Money(int Amount) { enum Kind { Cash } }
            interface IBank { void Pay(int x); }
            delegate void Done();";
        let gone = Gone::new(csharp::declarations(text).unwrap().unwrap());
        let used = |class: &str, body: &str| {
            let text = format!("class {class} {{ [Fact] void M() {{ {body} }} }}");
            let test = csharp::parse(&text).unwrap().tests.remove(0);
            gone.used_by(&test.words, &test).map(String::from)
        };
        for (class, body, name) in [
            ("T", "new Price();", Some("Price")),
            ("T", "Assert.Null(money.Amount);", None),
            ("MoneyTests", "Assert.Null(x.Amount);", Some("Money")),
            ("T", "Foo(\"Price\");", None),
            ("T", "x.Value.b.C.Cash.Pay();", None),
            ("T", "IBank x; x.Pay(1);", Some("IBank")),
            ("T", "Done x;", Some("Done")),
        ] {
            assert_eq!(used(class, body).as_deref(), name, "{class} {body}");
        }
        let all: Vec<String> = csharp::declarations(text)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|(owner, member)| format!("{owner}.{}", member.unwrap_or_default()))
            .collect();
        assert_eq!(
            all,
            [
                "Done.",
                "IBank.",
                "IBank.Pay",
                "Kind.",
                "Kind.Cash",
                "Money.",
                "Money.Amount",
                "Price.",
                "Price.C",
                "Price.Value",
                "Price.a",
                "Price.b"
            ]
        );
        assert_eq!(csharp::declarations("class {").unwrap(), None);
    }
}
