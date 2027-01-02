//! Recognizes assertions in C# code, by name, for the libraries that are in
//! use: the `Assert` classes of xUnit, NUnit and MSTest, FluentAssertions,
//! Shouldly, and the checks of Moq, NSubstitute and FakeItEasy.

use super::csharp::{children, hash, line, Source};
use std::collections::BTreeSet;
use tree_sitter::Node;

/// Where an assertion comes from. If a test uses none of the libraries that
/// it used before, its assertions were rewritten, and their number says
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Library {
    Assert,
    FluentAssertions,
    Shouldly,
    Moq,
    NSubstitute,
    FakeItEasy,
    /// Anything else that is named like an assertion.
    Other,
}

/// An assertion that is there but can hardly fail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trivial {
    /// What to say about it, without any values from the code.
    pub what: String,
    /// `false` if it could fail after all: `Assert.Equal(x, x)` does if the
    /// type of `x` has a broken `Equals`.
    pub certain: bool,
    pub line: u32,
}

/// A call, taken apart.
pub struct Call<'t, 's> {
    pub name: &'s str,
    /// What is in front of the name.
    pub receiver: Option<Node<'t>>,
    /// The last part of it: `Assert` for `Xunit.Assert.True()`.
    pub class: &'s str,
    pub arguments: Vec<Node<'t>>,
}

impl<'t, 's> Call<'t, 's> {
    pub fn new(source: &Source<'s>, node: Node<'t>) -> Option<Self> {
        let function = node.child_by_field_name("function")?;
        let receiver = function.child_by_field_name("expression");
        let list = node.child_by_field_name("arguments");
        let arguments = list.map(children).unwrap_or_default().into_iter();
        let arguments = arguments.filter(|a| a.kind() == "argument");
        Some(Call {
            name: source.last_name(function),
            receiver,
            class: match receiver.map(|r| r.kind()) {
                Some("identifier" | "member_access_expression" | "qualified_name") => {
                    source.last_name(receiver?)
                }
                _ => "",
            },
            arguments: arguments
                .filter_map(|a| {
                    let mut parts = children(a).into_iter();
                    parts.rfind(|p| p.is_named() && p.kind() != "comment")
                })
                .collect(),
        })
    }

    /// Whether this can be a method of the test class itself.
    pub fn is_own(&self, function: Node) -> bool {
        match function.kind() {
            "identifier" | "generic_name" => true,
            // `this` and `base` are not named nodes.
            "member_access_expression" => self.receiver.is_none_or(|r| !r.is_named()),
            _ => false,
        }
    }

    /// The library, if the call is an assertion.
    pub fn library(&self) -> Option<Library> {
        // These belong to an `Assert` class but check nothing.
        const OTHER: [&str; 9] = [
            "Multiple",
            "MultipleAsync",
            "EnterMultipleScope",
            "Ignore",
            "Inconclusive",
            "Skip",
            "SkipWhen",
            "SkipUnless",
            "Pass",
        ];
        let starts = |words: &[&str]| words.iter().any(|w| self.name.starts_with(w));
        if self.class.ends_with("Assert") {
            return (!OTHER.contains(&self.name)).then_some(Library::Assert);
        }
        if self.class == "Should" {
            return Some(Library::Shouldly);
        }
        // `Debug.Assert` is for the code itself.
        if ["Debug", "Trace", "Contract"].contains(&self.class) {
            return None;
        }
        match self.name {
            "Should" => Some(Library::FluentAssertions),
            "VerifyAll" | "VerifyNoOtherCalls" | "VerifyGet" | "VerifySet" | "VerifyAdd" => {
                Some(Library::Moq)
            }
            "Verify" if self.receiver.is_some() => Some(Library::Moq),
            "EnsureSuccessStatusCode" => Some(Library::Other),
            _ if starts(&["Should"]) => Some(Library::Shouldly),
            _ if starts(&["Received", "DidNotReceive"]) => Some(Library::NSubstitute),
            _ if starts(&["MustHave", "MustNotHave"]) => Some(Library::FakeItEasy),
            _ if starts(&["Assert", "Verify", "Expect"]) => Some(Library::Other),
            _ => None,
        }
    }

    /// Whether the assertion holds whatever the tested code does.
    pub fn trivial(&self, source: &Source, node: Node) -> Option<Trivial> {
        let method = match self.class {
            "" => self.name.to_string(),
            class => format!("{class}.{}", self.name),
        };
        let found = |what: &str, certain: bool| {
            Some(Trivial {
                what: format!("`{method}` {what}"),
                certain,
                line: line(node),
            })
        };
        let equal = |a: Node, b: Node| match source.same(a, b)? {
            Same::Value => found("compares a value with the same value", true),
            Same::Name => found("compares something with itself", false),
        };
        let fixed = |value: Node, wanted: bool| {
            let is = source.constant(value, 0) == Some(wanted);
            is.then(|| found("gets a fixed value", true)).flatten()
        };
        let exists = |value: Node| {
            // Other constructors are code that can throw, and a test may be
            // there for that.
            let is_new = source.solid(value) == "newobject()";
            let is = is_new || source.is_literal(value) && value.kind() != "null_literal";
            is.then(|| found("gets a fixed value", true)).flatten()
        };
        let arguments = &self.arguments;
        let (first, second) = (arguments.first().copied(), arguments.get(1).copied());

        if self.class.ends_with("Assert") {
            return match self.name {
                "True" | "IsTrue" => fixed(first?, true),
                "False" | "IsFalse" => fixed(first?, false),
                "Equal" | "AreEqual" | "StrictEqual" | "Same" | "AreSame" | "Equivalent" => {
                    equal(first?, second?)
                }
                "NotNull" | "IsNotNull" => exists(first?),
                "Null" | "IsNull" if first?.kind() == "null_literal" => {
                    found("gets a fixed value", true)
                }
                "Pass" => found("ends the test as passed", false),
                "That" => match second.map(|s| source.solid(s)).as_deref() {
                    Some("Is.False") => fixed(first?, false),
                    Some(text) if text.starts_with("Is.EqualTo(") => {
                        let expected = Call::new(source, second?)?;
                        equal(first?, *expected.arguments.first()?)
                    }
                    Some(text) if text.starts_with("Is.") && text != "Is.True" => None,
                    Some(text) if text.starts_with("Has.") || text.starts_with("Does.") => None,
                    _ => fixed(first?, true),
                },
                _ => None,
            };
        }
        // `x.Should().Be(1)` and `x.ShouldBe(1)`: what matters is `x`.
        let (value, name) = match self.name.strip_prefix("Should") {
            Some(rest) => (self.receiver?, rest),
            None => {
                let should = self
                    .receiver
                    .filter(|r| r.kind() == "invocation_expression")?;
                let should = Call::new(source, should)?;
                (
                    should.receiver.filter(|_| should.name == "Should")?,
                    self.name,
                )
            }
        };
        match name {
            "BeTrue" => fixed(value, true),
            "BeFalse" => fixed(value, false),
            "Be" => equal(value, first?),
            "NotBeNull" => exists(value),
            _ => None,
        }
    }
}

enum Same {
    Value,
    Name,
}

/// Deeper expressions are not looked into.
const DEPTH: usize = 20;

impl Source<'_> {
    fn is_literal(&self, node: Node) -> bool {
        match node.kind() {
            "prefix_unary_expression" => {
                let value = node.named_child(0);
                self.text(node).starts_with('-') && value.is_some_and(|v| self.is_literal(v))
            }
            // An interpolated text is not a literal.
            kind => kind.ends_with("_literal"),
        }
    }

    fn same(&self, a: Node, b: Node) -> Option<Same> {
        if self.solid(a) != self.solid(b) {
            return None;
        }
        // Calls and the like can give different results each time.
        let mut is_name = true;
        super::csharp::walk(a, &mut |node| {
            is_name &= !node.is_named()
                || ["identifier", "member_access_expression"].contains(&node.kind());
            is_name
        });
        match self.is_literal(a) {
            true => Some(Same::Value),
            false => is_name.then_some(Same::Name),
        }
    }

    /// The value of a condition that does not depend on anything.
    fn constant(&self, node: Node, depth: usize) -> Option<bool> {
        if depth > DEPTH {
            return None;
        }
        let value = |node: Option<Node>| self.constant(node?, depth + 1);
        match node.kind() {
            "boolean_literal" => Some(self.text(node) == "true"),
            "parenthesized_expression" => value(node.named_child(0)),
            "prefix_unary_expression" if self.text(node).starts_with('!') => {
                value(node.named_child(0)).map(|v| !v)
            }
            "binary_expression" => {
                let side = |name: &str| node.child_by_field_name(name);
                let (left, right) = (side("left"), side("right"));
                match self.text(side("operator")?) {
                    "||" => match (value(left), value(right)) {
                        (Some(true), _) | (_, Some(true)) => Some(true),
                        (Some(false), Some(false)) => Some(false),
                        _ => None,
                    },
                    "&&" => match (value(left), value(right)) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    },
                    "==" => match self.same(left?, right?) {
                        Some(Same::Value) => Some(true),
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

/// What a method checks.
#[derive(Debug, Clone, Default)]
pub struct Checks {
    pub assertions: Vec<Assertion>,
    pub trivial: Vec<Trivial>,
    /// Functions that the method calls without an object or class in front,
    /// and that are not in the same file. They could check something.
    pub unknown: BTreeSet<String>,
    /// The methods of the same file that it calls, directly or not, with
    /// their class.
    pub called: BTreeSet<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct Assertion {
    /// A hash of the text without whitespace.
    pub text: u64,
    /// The names and values in it, hashed and sorted.
    pub words: Vec<u64>,
    /// More than one for a method in the same file that checks several things.
    pub count: usize,
    pub libraries: BTreeSet<Library>,
}

impl Assertion {
    pub fn one(text: String, words: Vec<u64>, library: Option<Library>) -> Self {
        Assertion {
            text: hash(&text),
            words,
            count: 1,
            libraries: library.into_iter().collect(),
        }
    }
}

impl Checks {
    pub fn count(&self) -> usize {
        let counts = self.assertions.iter().map(|a| a.count);
        counts.fold(0, usize::saturating_add)
    }

    pub fn libraries(&self) -> BTreeSet<Library> {
        let all = self.assertions.iter().flat_map(|a| &a.libraries);
        all.copied().collect()
    }
}
