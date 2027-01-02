//! What the methods of a file check, together with the methods that they call.

use super::assertions::{Assertion, Call, Checks, Library};
use super::csharp::{children_of_kind, walk, Source, Words};
use std::collections::{BTreeMap, BTreeSet};
use tree_sitter::Node;

/// What a method does with assertions, before its calls are looked up.
#[derive(Default)]
pub struct Method {
    class: String,
    name: String,
    parameters: usize,
    checks: Checks,
    calls: Vec<OwnCall>,
}

/// A call that may be of another method in the same file.
struct OwnCall {
    /// The class in front of the name. Empty for a method of the class itself.
    class: String,
    name: String,
    arguments: usize,
    /// What it is if there is no such method, and nothing counts as a check.
    assertion: Assertion,
}

/// All methods of a file.
#[derive(Default)]
pub struct Methods {
    all: Vec<Method>,
    names: BTreeMap<String, Vec<usize>>,
    /// Which of them are tests.
    pub tests: Vec<usize>,
    /// There is a `using static Xunit.Assert` or the like.
    statics: bool,
}

/// How far calls from one method to the next are followed.
const CALLS: usize = 20;

impl Methods {
    pub fn new(statics: bool) -> Self {
        Methods {
            statics,
            ..Default::default()
        }
    }

    pub fn add(&mut self, method: Method, is_test: bool) {
        let at = self.all.len();
        self.tests.extend(is_test.then_some(at));
        self.names.entry(method.name.clone()).or_default().push(at);
        self.all.push(method);
    }

    /// The checks of a method, with those of the methods that it calls.
    pub fn checks(&self, at: usize) -> Checks {
        let mut known = BTreeMap::new();
        self.follow(at, 0, &mut known)
    }

    fn follow(&self, at: usize, depth: usize, known: &mut BTreeMap<usize, Checks>) -> Checks {
        if let Some(checks) = known.get(&at) {
            return checks.clone();
        }
        let method = &self.all[at];
        let mut checks = method.checks.clone();
        // A method that calls itself adds nothing.
        known.insert(at, Checks::default());
        for call in &method.calls {
            let mut assertion = call.assertion.clone();
            match self.find(&method.class, call) {
                Some(next) => {
                    let called = &self.all[next];
                    let name = (called.class.clone(), called.name.clone());
                    checks.called.insert(name);
                    if depth == CALLS {
                        continue;
                    }
                    let inner = self.follow(next, depth + 1, known);
                    assertion.count = inner.count();
                    assertion.libraries = inner.libraries();
                    checks.called.extend(inner.called);
                    checks.unknown.extend(inner.unknown);
                    if assertion.count > 0 {
                        checks.assertions.push(assertion);
                    }
                }
                None if !assertion.libraries.is_empty() => checks.assertions.push(assertion),
                None if !call.class.is_empty() => {}
                None if self.statics => {
                    assertion.libraries.insert(Library::Assert);
                    checks.assertions.push(assertion);
                }
                None => _ = checks.unknown.insert(call.name.clone()),
            }
        }
        known.insert(at, checks.clone());
        checks
    }

    /// The method that is called: best in the same class and with as many
    /// parameters as there are arguments.
    fn find(&self, class: &str, call: &OwnCall) -> Option<usize> {
        let fits = |method: &Method| {
            let last = method.class.rsplit('.').next().unwrap_or_default();
            call.class.is_empty() || call.class == last
        };
        let named = self.names.get(&call.name)?.iter().copied();
        named.filter(|i| fits(&self.all[*i])).max_by_key(|i| {
            let method = &self.all[*i];
            let fits = method.parameters == call.arguments;
            (method.class == class, fits, std::cmp::Reverse(*i))
        })
    }
}

impl Source<'_> {
    /// Whether the methods of an `Assert` class can be used without its name.
    pub fn has_static_assert(&self, root: Node) -> bool {
        let usings = children_of_kind(root, "using_directive").into_iter();
        let names = usings.map(|u| self.solid(u));
        let mut statics = names.filter(|n| n.contains("usingstatic"));
        statics.any(|n| n.ends_with("Assert;") || n.ends_with("Should;"))
    }

    pub fn method(&self, node: Node, class: &str) -> Method {
        let parameters = node.child_by_field_name("parameters");
        let mut method = Method {
            class: class.to_string(),
            name: self.field(node, "name").to_string(),
            parameters: parameters.map_or(0, |p| children_of_kind(p, "parameter").len()),
            ..Default::default()
        };
        let mut add = |text: &str| {
            let assertion = Assertion::one(text.to_string(), Vec::new(), Some(Library::Assert));
            method.checks.assertions.push(assertion);
        };
        for attribute in self.attributes(node) {
            let has_result = |(name, _): &(Option<&str>, _)| *name == Some("ExpectedResult");
            if attribute.name == "ExpectedException" {
                add("ExpectedException");
            } else if attribute.is_test() && attribute.arguments.iter().any(has_result) {
                add("ExpectedResult");
                break;
            }
        }
        let Some(body) = node.child_by_field_name("body") else {
            return method;
        };
        let words = self.words(body);
        let mut local = BTreeSet::new();
        walk(body, &mut |node| {
            match node.kind() {
                "local_function_statement" => {
                    // What is in it is counted here.
                    local.insert(self.field(node, "name"));
                }
                // `Is.Not.Null.And.Not.Empty`, `x.Should().Be(1).And.Be(2)`
                "member_access_expression" if self.field(node, "name") == "And" => {
                    let words = words.within(node, false);
                    let assertion = Assertion::one(self.solid(node), words, None);
                    method.checks.assertions.push(assertion);
                }
                "invocation_expression" => return self.call(node, &words, &mut method),
                _ => {}
            }
            true
        });
        let is_local = |c: &OwnCall| c.class.is_empty() && local.contains(c.name.as_str());
        method.calls.retain(|call| !is_local(call));
        method
    }

    /// Notes a call. Returns whether there can be more in it.
    fn call(&self, node: Node, words: &Words, method: &mut Method) -> bool {
        let function = node.child_by_field_name("function");
        let (Some(call), Some(function)) = (Call::new(self, node), function) else {
            return true;
        };
        if let Some(trivial) = call.trivial(self, node) {
            method.checks.trivial.push(trivial);
            return false;
        }
        let library = call.library();
        let is_own = call.is_own(function);
        if is_own && call.name == "nameof" {
            return true;
        }
        let assertion = || {
            let words = words.within(node, false);
            Assertion::one(self.solid(node), words, library)
        };
        if is_own || !call.class.is_empty() && library != Some(Library::Assert) {
            method.calls.push(OwnCall {
                class: call.class.to_string(),
                name: call.name.to_string(),
                arguments: call.arguments.len(),
                assertion: assertion(),
            });
        } else if library.is_some() {
            method.checks.assertions.push(assertion());
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::csharp::{parse, Test};
    use super::*;

    /// The last test in a class with this text.
    fn test(text: &str) -> Test {
        let file = parse(&format!("class C {{ {text} }}")).unwrap();
        assert_eq!(file.broken, None, "{text}");
        file.tests.into_iter().next_back().expect("a test")
    }

    fn checks(body: &str) -> Checks {
        test(&format!("[Fact] void M() {{ {body} }}")).checks
    }

    #[test]
    fn assertions_can_be_deep_inside_each_other() {
        // This takes minutes if the code is looked through again for each.
        let (open, close) = ("Assert.True(a.B(c => ".repeat(2000), "))".repeat(2000));
        assert_eq!(checks(&format!("{open}x{close};")).count(), 2000);
    }

    #[test]
    fn counts_assertions_by_library() {
        use Library::*;
        for (body, count, library) in [
            ("Assert.Equal(1, x);", 1, Some(Assert)),
            ("Xunit.Assert.Equal<int>(1, x);", 1, Some(Assert)),
            (
                "global::NUnit.Framework.Legacy.ClassicAssert.IsTrue(x);",
                1,
                Some(Assert),
            ),
            ("CollectionAssert.AreEqual(a, b);", 1, Some(Assert)),
            (
                "Assert.That(x, Is.Not.Null.And.Not.Empty);",
                2,
                Some(Assert),
            ),
            (
                "var e = await Assert.ThrowsAsync<E>(() => F());",
                1,
                Some(Assert),
            ),
            ("Assert.Equal(1, Assert.Single(x));", 2, Some(Assert)),
            (
                "x.Should().Be(1, \"text\").And.NotBe(2);",
                2,
                Some(FluentAssertions),
            ),
            ("x?.Y.Should().Be(1);", 1, Some(FluentAssertions)),
            ("x.ShouldBe(1);", 1, Some(Shouldly)),
            ("Should.Throw<E>(() => F());", 1, Some(Shouldly)),
            ("mock.Verify(m => m.F(), Times.Once());", 1, Some(Moq)),
            ("sub.DidNotReceive().F();", 1, Some(NSubstitute)),
            (
                "A.CallTo(() => x.F()).MustHaveHappened();",
                1,
                Some(FakeItEasy),
            ),
            ("response.EnsureSuccessStatusCode();", 1, Some(Other)),
            ("await Verify(x);", 1, Some(Other)),
            ("page.AssertTitle(\"x\");", 1, Some(Other)),
            (
                "foreach (var i in x) { if (i > 0) Assert.True(i); }",
                1,
                Some(Assert),
            ),
            ("Debug.Assert(x != null);", 0, None),
            ("Assert.Multiple(() => { });", 0, None),
            ("var s = \"Assert.True(x)\"; /* Assert.True(x); */", 0, None),
            ("F(nameof(Assert.Equal));", 0, None),
        ] {
            let found = checks(body);
            assert_eq!(found.count(), count, "{body}");
            assert_eq!(found.libraries(), library.into_iter().collect(), "{body}");
        }
    }

    #[test]
    fn finds_assertions_that_cannot_fail() {
        for (body, certain) in [
            ("Assert.True(true);", true),
            ("Assert.True((true), \"text\");", true),
            ("Assert.True(x || true);", true),
            ("Assert.True(1 == 1);", true),
            ("Assert.True(!false && (x || !false));", true),
            ("Assert.IsFalse(x && false);", true),
            ("Assert.That(true);", true),
            ("Assert.That(true, Is.True);", true),
            ("Assert.That(false, Is.False, \"text\");", true),
            ("Assert.That(1, Is.EqualTo(1));", true),
            ("Assert.Equal(expected: \"a\", actual: \"a\");", true),
            ("Assert.Equal(-1, -1);", true),
            ("Assert.NotNull(new object());", true),
            ("Assert.NotNull(\"x\");", true),
            ("Assert.Null(null);", true),
            ("true.Should().BeTrue();", true),
            ("1.Should().Be(1);", true),
            ("false.ShouldBeFalse();", true),
            ("\"a\".ShouldBe(\"a\");", true),
            ("Assert.Equal(x, x);", false),
            ("Assert.Same(this.X.Y, this.X.Y);", false),
            ("x.Value.Should().Be(x.Value);", false),
            ("Assert.Pass();", false),
        ] {
            let found = checks(body);
            assert_eq!(found.trivial.len(), 1, "{body}");
            assert_eq!(found.trivial[0].certain, certain, "{body}");
            assert_eq!(found.count(), 0, "{body}");
        }
        for body in [
            "Assert.True(false);",
            "Assert.True(x);",
            "Assert.True(x && true);",
            "Assert.True(1 == 2);",
            "Assert.False(true);",
            "Assert.Equal(1, 2);",
            "Assert.Equal(x, y);",
            "Assert.Equal(Next(), Next());",
            "Assert.Equal(x[0], x[0]);",
            "Assert.That(x, Is.True);",
            "Assert.That(true, Is.EqualTo(x));",
            "Assert.NotNull(null);",
            "Assert.NotNull(x);",
            "Assert.NotNull(new Price(1));",
            "Assert.Null(x);",
            "x.Should().BeTrue();",
            "true.Should().Be(x);",
            "x.ShouldBe(1);",
        ] {
            let found = checks(body);
            assert!(found.trivial.is_empty(), "{body}");
            assert_eq!(found.count(), 1, "{body}");
        }
    }

    #[test]
    fn a_very_deep_condition_is_no_problem() {
        let condition = vec!["x"; 30_000].join(" || ");
        let found = checks(&format!("Assert.True({condition} || true);"));
        assert_eq!(found.trivial.len(), 1);
    }

    #[test]
    fn follows_methods_in_the_same_file() {
        let count = |text: &str| {
            let checks = test(text).checks;
            (
                checks.count(),
                checks.unknown.into_iter().collect::<Vec<_>>(),
            )
        };
        let none: Vec<String> = Vec::new();
        for (text, want) in [
            ("void A() => B(); void B() { Assert.Null(x); Assert.True(y); } [Fact] void M() { A(); this.A(); }", 4),
            ("[Fact] void M() { D.A(1); } static class D { void A(int x) => Assert.Null(x); }", 1),
            // By the number of arguments.
            ("void A(int x) => Assert.Null(x); void A() { } [Fact] void M() { A(1); A(); }", 1),
            // Endless recursion ends here too.
            ("void A() { A(); B(); Assert.Null(x); } void B() => A(); [Fact] void M() => A();", 1),
            ("[Fact] void M() { void A() => Assert.Null(x); A(); A(); }", 1),
            ("[Fact] void M() { D.Unknown(); d.Unknown(); }", 0),
        ] {
            assert_eq!(count(text), (want, none.clone()), "{text}");
        }
        let text = "void A() => C(); [Fact] void M() { A(); B<int>(); base.D(); }";
        assert_eq!(count(text), (0, ["B", "C", "D"].map(String::from).to_vec()));
    }

    #[test]
    fn a_chain_of_methods_is_not_followed_forever() {
        let chain: String = (0..5000)
            .map(|i| format!("void F{i}() => F{}(); ", i + 1))
            .collect();
        let found = test(&format!("{chain} [Fact] void M() => F0();")).checks;
        assert_eq!(found.count(), 0);
    }

    #[test]
    fn attributes_can_check_too() {
        for (text, count) in [
            ("[TestMethod, ExpectedException(typeof(E))] void M() { }", 1),
            ("[TestCase(1, ExpectedResult = 1), TestCase(2, ExpectedResult = 2)] int M(int x) => x;", 1),
            ("[Test(ExpectedResult = 1)] int M() => 1;", 1),
        ] {
            assert_eq!(test(text).checks.count(), count, "{text}");
        }
    }
}
