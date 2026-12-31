//! Finds the tests in a report that are new or changed.
//!
//! A TRX report has no source paths, only class and method names. So the
//! names are looked up in the changed test files, and a test counts as new if
//! its source text was not there before. This is done by names, brackets and
//! indentation, without a parser for each language. Where that fails the test
//! is not selected, and the verdict can only become "inconclusive", never
//! "proven".

use super::results::{Results, TestId};
use std::collections::HashSet;

/// A changed test file.
pub struct TestFile {
    pub path: String,
    pub text: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct NewTest {
    pub id: TestId,
    pub file: String,
}

/// The new and changed tests, and the changed files that have none of them.
/// `before` are the texts of the changed test files at the base commit: all
/// together, because a file can have been renamed.
pub fn new_tests(
    results: &Results,
    files: &[TestFile],
    before: &[String],
) -> (Vec<NewTest>, Vec<String>) {
    let sources: Vec<Source> = files.iter().map(|f| Source::new(&f.text)).collect();
    let old: Vec<Source> = before.iter().map(|text| Source::new(text)).collect();
    let mut without: Vec<bool> = vec![true; files.len()];
    let mut found = Vec::new();
    for (id, result) in results {
        let class = last_segment(&id.class);
        for (i, (file, source)) in files.iter().zip(&sources).enumerate() {
            if !source.may_have(id, result.file.as_deref(), &file.path) {
                continue;
            }
            let old: Vec<String> = old.iter().flat_map(|s| s.tests(class, &id.name)).collect();
            let new = source.tests(class, &id.name);
            if new.iter().any(|text| !old.contains(text)) {
                without[i] = false;
                found.push(NewTest {
                    id: id.clone(),
                    file: file.path.clone(),
                });
                break;
            }
        }
    }
    let without = files.iter().zip(without).filter(|(_, without)| *without);
    (found, without.map(|(f, _)| f.path.clone()).collect())
}

/// `Shop.Tests.Outer+Inner(1)` has the segments `Shop`, `Tests`, `Outer` and
/// `Inner`. The arguments of a test fixture do not belong to the name.
fn segments(class: &str) -> impl Iterator<Item = &str> {
    let name = class.split(['(', '<', '`']).next().unwrap_or_default();
    name.split(['.', '+', '$', ':', '/', '\\'])
        .filter(|s| !s.is_empty())
}

fn last_segment(class: &str) -> &str {
    segments(class).last().unwrap_or_default()
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether both name the same file. One of them can be longer, because the
/// tests may run in a subfolder or report absolute paths.
fn same_file(a: &str, b: &str) -> bool {
    let clean = |path: &str| {
        let path = path.replace('\\', "/");
        path.trim_start_matches("./").to_string()
    };
    let (a, b) = (clean(a), clean(b));
    let ends = |long: &str, short: &str| {
        long.strip_suffix(short)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
    };
    !a.is_empty() && !b.is_empty() && (ends(&a, &b) || ends(&b, &a))
}

struct Source<'a> {
    text: &'a str,
    lines: Vec<&'a str>,
    words: HashSet<&'a str>,
}

impl<'a> Source<'a> {
    fn new(text: &'a str) -> Self {
        Source {
            text,
            lines: text.lines().collect(),
            words: text.split(|c| !is_word(c)).collect(),
        }
    }

    /// Whether a test of this class can come from this file.
    fn may_have(&self, id: &TestId, reported: Option<&str>, path: &str) -> bool {
        if let Some(reported) = reported {
            return same_file(reported, path);
        }
        // vitest: the class is the path.
        if same_file(&id.class, path) {
            return true;
        }
        // pytest: the class starts with the path, with dots.
        let module = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
        let module = format!(".{}", module.replace('/', "."));
        let mut ends = id.class.match_indices('.').map(|(at, _)| at);
        if ends.any(|at| module.ends_with(&format!(".{}", &id.class[..at])))
            || !id.class.is_empty() && module.ends_with(&format!(".{}", id.class))
        {
            return true;
        }
        // Others: the file declares the class and its namespace.
        !last_segment(&id.class).is_empty()
            && segments(&id.class).all(|segment| self.words.contains(segment))
    }

    /// The source text of the test, without whitespace. More than one if the
    /// name is overloaded.
    fn tests(&self, class: &str, name: &str) -> Vec<String> {
        // vitest: "outer > inner > the name in the source".
        let name = name.rsplit(" > ").next().unwrap_or(name);
        if name.is_empty() || !self.text.contains(name) {
            return Vec::new();
        }
        (0..self.lines.len())
            .filter(|at| declares(self.lines[*at], name))
            .filter(|at| self.class_of(*at).is_none_or(|c| c == class))
            .map(|at| self.body(at))
            .collect()
    }

    /// The class around a line, if there is one.
    fn class_of(&self, at: usize) -> Option<&'a str> {
        let inner = indent(self.lines[at]);
        let above = self.lines[..at].iter().rev();
        above
            .filter(|line| !line.trim().is_empty() && indent(line) < inner && !is_comment(line))
            .find_map(|line| {
                let mut words = line.split(|c| !is_word(c)).filter(|w| !w.is_empty());
                words.find(|w| ["class", "record", "struct", "object", "module"].contains(w))?;
                words.next()
            })
    }

    /// From the attributes above a declaration to its end.
    fn body(&self, at: usize) -> String {
        let level = indent(self.lines[at]);
        let mut first = at;
        for i in (0..at).rev() {
            let line = self.lines[i];
            let is_attribute = line.trim_start().starts_with(['[', '@']);
            if indent(line) == level && is_attribute {
                first = i;
            } else if line.trim().is_empty() || indent(line) <= level {
                break;
            }
        }
        let mut last = at;
        for (i, line) in self.lines.iter().enumerate().skip(at + 1) {
            let start = line.trim_start();
            if start.is_empty() || is_comment(line) && indent(line) <= level {
                // Belongs to this test only if more of it follows.
                continue;
            }
            let is_bracket = start.starts_with(['{', '}', ')', ']']);
            if indent(line) < level || indent(line) == level && !is_bracket {
                break;
            }
            last = i;
        }
        let text = self.lines[first..=last].concat();
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }
}

fn indent(line: &str) -> usize {
    line.chars()
        .take_while(|c| c.is_whitespace())
        .map(|c| if c == '\t' { 4 } else { 1 })
        .sum()
}

fn is_comment(line: &str) -> bool {
    let line = line.trim_start();
    ["//", "#", "/*", "* "].iter().any(|s| line.starts_with(s))
}

/// Whether a line declares a test: `void Name(`, `def name(`, or a string
/// with the name, as in `it("name", ...)`.
fn declares(line: &str, name: &str) -> bool {
    if is_comment(line) {
        return false;
    }
    let mut places = line.match_indices(name).map(|(at, _)| {
        let (before, rest) = line.split_at(at);
        (before, &rest[name.len()..])
    });
    places.any(|(before, after)| {
        let quote = before.chars().next_back().filter(|c| "\"'`".contains(*c));
        if quote.is_some() && after.starts_with(quote.unwrap_or_default()) {
            return true;
        }
        let is_name = name.chars().all(is_word)
            && before.ends_with(char::is_whitespace)
            && after.trim_start().starts_with(['(', '<']);
        // `new Name(` and `return Name(` use the name.
        let word = before.trim_end().rsplit(|c| !is_word(c)).next();
        let is_use = ["new", "return", "await", "throw", "else", "yield", "in"];
        let declared = before
            .trim_end()
            .ends_with(|c| is_word(c) || ">]?*".contains(c));
        is_name && declared && word.is_none_or(|w| !is_use.contains(&w))
    })
}

#[cfg(test)]
mod tests {
    use super::super::results::{Outcome, TestResult};
    use super::*;

    /// The names of the new tests in one file, and whether it has none.
    fn select(path: &str, old: &str, new: &str, ids: &[(&str, &str)]) -> Vec<String> {
        select_with(path, None, old, new, ids)
    }

    fn select_with(
        path: &str,
        reported: Option<&str>,
        old: &str,
        new: &str,
        ids: &[(&str, &str)],
    ) -> Vec<String> {
        let result = TestResult {
            outcome: Outcome::Passed,
            file: reported.map(String::from),
        };
        let id = |(class, name): &(&str, &str)| TestId {
            class: class.to_string(),
            name: name.to_string(),
        };
        let results: Results = ids.iter().map(|i| (id(i), result.clone())).collect();
        let files = [TestFile {
            path: path.to_string(),
            text: new.to_string(),
        }];
        let (found, without) = new_tests(&results, &files, &[old.to_string()]);
        assert_eq!(found.is_empty(), !without.is_empty());
        found.into_iter().map(|t| t.id.name).collect()
    }

    const CS: &str = r#"namespace Shop.Tests
{
    public class PriceTests : Base
    {
        public PriceTests() { }

        [Fact]
        public void A()
        {
            Assert.Equal(1, Price());
        }

        [Theory]
        [InlineData(1)]
        public async Task<int> B(int x)
        {
            Assert.Equal(x, A(1));
        }

        private int Price() => 1;
    }
}
"#;
    const CS_IDS: [(&str, &str); 3] = [
        ("Shop.Tests.PriceTests", "A"),
        ("Shop.Tests.PriceTests", "B"),
        ("Shop.Other.PriceTests", "A"),
    ];

    fn select_cs(new: &str) -> Vec<String> {
        select("t/PriceTests.cs", CS, new, &CS_IDS)
    }

    #[test]
    fn finds_what_changed_in_csharp() {
        assert!(select_cs(CS).is_empty());
        let change = |from: &str, to: &str| {
            assert!(CS.contains(from), "{from}");
            select_cs(&CS.replacen(from, to, 1))
        };
        assert_eq!(change("Assert.Equal(1,", "Assert.Equal(2,"), ["A"]);
        assert_eq!(change("(1)]", "(1)]\n        [InlineData(2)]"), ["B"]);
        assert_eq!(change("[Fact]", "[Fact(Skip = \"x\")]"), ["A"]);
        // Outside of the tests, or only whitespace and line endings.
        assert!(change("Price() => 1", "Price() => 2").is_empty());
        assert!(change("PriceTests() { }", "PriceTests() { X(); }").is_empty());
        assert!(change("(1, Price())", "(1,\n                Price())").is_empty());
        assert!(select_cs(&CS.replace('\n', "\r\n")).is_empty());
        // A new test between or behind old ones does not change those.
        let c = "[Fact]\n        public void C()\n        {\n        }\n";
        let between = format!("// About C.\n        {c}\n        [Theory]");
        let ids = [CS_IDS[0], CS_IDS[1], ("Shop.Tests.PriceTests", "C")];
        let new = CS.replacen("[Theory]", &between, 1);
        assert_eq!(select("t/PriceTests.cs", CS, &new, &ids), ["C"]);
        let behind = format!("=> 1;\n\n        {c}");
        let new = CS.replacen("=> 1;\n", &behind, 1);
        assert_eq!(select("t/PriceTests.cs", CS, &new, &ids), ["C"]);
    }

    #[test]
    fn a_new_last_test_does_not_change_the_one_before() {
        let class = |body: &str| format!("class T\n{{\n{body}}}\n");
        let test = |n: &str| format!("    void {n}()\n    {{\n        X();\n    }}\n");
        let (a, b) = (test("A"), test("B"));
        let ids = [("T", "A"), ("T", "B")];
        let got = select("t.cs", &class(&a), &class(&format!("{a}\n{b}")), &ids);
        assert_eq!(got, ["B"]);
        // Removing a test does not change the others either.
        let got = select("t.cs", &class(&format!("{a}\n{b}")), &class(&a), &ids);
        assert!(got.is_empty());
    }

    #[test]
    fn the_class_must_be_the_right_one() {
        let text = |x: &str| {
            format!("class One\n{{\n    void Same() {{ X({x}); }}\n}}\nclass Two\n{{\n    void Same() {{ }}\n}}\n")
        };
        let ids = [("One", "Same"), ("Two", "Same")];
        let results = |file: &str, old: &str, new: &str| {
            let files = [TestFile {
                path: file.into(),
                text: new.into(),
            }];
            let result = TestResult {
                outcome: Outcome::Passed,
                file: None,
            };
            let all: Results = ids
                .iter()
                .map(|(class, name)| {
                    let (class, name) = (class.to_string(), name.to_string());
                    (TestId { class, name }, result.clone())
                })
                .collect();
            let (found, _) = new_tests(&all, &files, &[old.to_string()]);
            found.into_iter().map(|t| t.id.class).collect::<Vec<_>>()
        };
        assert_eq!(results("t.cs", &text("1"), &text("2")), ["One"]);
    }

    #[test]
    fn a_name_in_a_comment_or_a_call_is_not_a_test() {
        for line in [
            "    // public void A()",
            "        A();",
            "        x.A();",
            "        return A();",
            "        var a = new A();",
            "        public void AB()",
            "        \"A",
        ] {
            assert!(!declares(line, "A"), "{line}");
        }
        for line in [
            "    public void A()",
            "    async Task<int> A<T>(T x)",
            "def A(self):",
            "func A(t *testing.T) {",
            "  it('A', () => {",
            "    fun `A`() {",
        ] {
            assert!(declares(line, "A"), "{line}");
        }
    }

    #[test]
    fn finds_what_changed_in_python() {
        let old = "import x\n\ndef test_a():\n    assert 1\n\nclass TestB:\n    def test_c(self):\n        assert 2\n";
        let ids = [
            ("tests.unit.test_x", "test_a"),
            ("tests.unit.test_x.TestB", "test_c"),
            ("tests.unit.test_y", "test_a"),
        ];
        let path = "backend/tests/unit/test_x.py";
        assert!(select(path, old, old, &ids).is_empty());
        let new = old.replace("assert 1", "assert 3");
        assert_eq!(select(path, old, &new, &ids), ["test_a"]);
        let new = old.replace("assert 2", "assert 3");
        assert_eq!(select(path, old, &new, &ids), ["test_c"]);
    }

    #[test]
    fn finds_what_changed_in_typescript() {
        let old = "describe('sum', () => {\n  it('adds', () => {\n    expect(1)\n  })\n})\n";
        let new = "describe('sum', () => {\n  it('adds', () => {\n    expect(1)\n  })\n  it('adds (fast)', () => {\n    expect(2)\n  })\n})\n";
        let ids = [
            ("src/sum.test.ts", "sum > adds"),
            ("src/sum.test.ts", "sum > adds (fast)"),
        ];
        let got = select("web/src/sum.test.ts", old, new, &ids);
        assert_eq!(got, ["sum > adds (fast)"]);
        // The report can name the file itself; then nothing else counts.
        let ids = [("anything", "adds (fast)")];
        let path = "web/src/sum.test.ts";
        let at = |file: &str| select_with(path, Some(file), old, new, &ids);
        assert_eq!(at("/tmp/w/web/src/sum.test.ts").len(), 1);
        assert_eq!(at(r"src\sum.test.ts").len(), 1);
        assert!(at("src/other.test.ts").is_empty());
        assert!(at("src/xsum.test.ts").is_empty());
    }
}
