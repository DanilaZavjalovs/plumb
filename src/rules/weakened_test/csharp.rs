//! Finds the tests in a C# file and what was done to them.
//!
//! The syntax tree comes from tree-sitter. It knows no types, so a test is
//! recognized by the names of its attributes, as they are in xUnit, NUnit and
//! MSTest.

use super::assertions::Checks;
use super::branches::{Branches, Unread};
use super::methods::Methods;
use anyhow::{Context, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use tree_sitter::{Node, Parser, Tree};

/// What plumb needs to know about a C# file.
#[derive(Debug, Default)]
pub struct File {
    /// Set if the file could not be parsed. Nothing else is filled in then: a
    /// test that seems to be missing may just not be understood.
    pub broken: Option<Broken>,
    /// Branches of `#if` that could not be read together with the others.
    pub unread: Vec<Unread>,
    pub tests: Vec<Test>,
    /// The other methods, by class and name, and the line they are in.
    pub methods: BTreeMap<(String, String), u32>,
    /// `[assembly: Ignore]` and the like, for all tests of a project.
    pub assembly: Vec<Skip>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken {
    /// Where the first error is, if the parser can tell.
    pub line: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Test {
    /// With the classes around it: `Outer.Inner`.
    pub class: String,
    pub name: String,
    /// The types and names of the parameters, to tell overloads apart.
    pub parameters: String,
    pub line: u32,
    /// The names and values in the body, hashed and sorted. Two tests with
    /// much the same words are the same test under another name.
    pub words: Vec<u64>,
    /// Only the names, each once.
    pub names: Vec<u64>,
    /// Set if the test never runs.
    pub off: Option<Skip>,
    /// What skips the test only sometimes, or may do so.
    pub conditions: Vec<Skip>,
    pub rows: Vec<Row>,
    pub checks: Checks,
}

impl Test {
    pub fn full_name(&self) -> String {
        format!("{}.{}", self.class, self.name)
    }
}

/// Something that keeps a test from running.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    /// As in the code, without any values: `[Ignore]` or ``Skip` in `[Fact]`.
    pub what: String,
    pub line: u32,
    /// The attribute is on the class, not on the test.
    pub on_class: bool,
}

/// An attribute with data for a test, such as `[InlineData(1, 2)]`.
#[derive(Debug, Clone)]
pub struct Row {
    /// The attribute without what skips it.
    pub data: String,
    /// One set of values. Attributes such as `[MemberData]` can give many.
    pub single: bool,
    pub off: Option<Skip>,
}

/// Whether the text can have a test in it. Saves parsing most files.
pub fn may_have_tests(text: &str) -> bool {
    ["Test", "Fact", "Theory"].iter().any(|w| text.contains(w))
}

/// Whether a part of a file can have a test in it, or something that weakens
/// one: an assertion or what skips it.
pub fn may_matter(text: &str) -> bool {
    const WORDS: [&str; 7] = [
        "Assert", "Should", "Verify", "Received", "Skip", "Ignore", "Explicit",
    ];
    may_have_tests(text) || WORDS.iter().any(|w| text.contains(w))
}

fn tree(text: &str) -> Result<Tree> {
    let mut parser = Parser::new();
    parser
        .set_language(&tree_sitter_c_sharp::LANGUAGE.into())
        .context("cannot load the C# grammar")?;
    parser
        .parse(text, None)
        .context("the C# parser gave no result")
}

/// The text without comments and `using` directives. Nothing if the parser does
/// not understand all of it: then a comment could be something else.
pub fn code_only(text: &str) -> Result<Option<String>> {
    let tree = tree(text)?;
    if tree.root_node().has_error() {
        return Ok(None);
    }
    let (mut code, mut end) = (String::new(), 0);
    walk(tree.root_node(), &mut |node| {
        let is_code = !matches!(
            node.kind(),
            "comment" | "documentation_comment" | "using_directive"
        );
        if !is_code {
            code.push_str(&text[end..node.start_byte()]);
            end = node.end_byte();
        }
        is_code
    });
    code.push_str(&text[end..]);
    Ok(Some(code))
}

/// A text that could be parsed.
struct Parsed {
    /// Without directives and without the branches in `unread`. Everything
    /// else is where it was.
    text: String,
    tree: Tree,
    branches: Branches,
    unread: Vec<Unread>,
}

/// How often a file is parsed again to find the branches that do not fit.
const TRIES: usize = 40;

/// Reads the branches of `#if` together. This fails for some, for example if
/// there are two versions of the start of a method. Of these only the first
/// branch is read. Nothing if the text cannot be parsed like that either.
fn parse_branches(text: &str) -> Result<Option<Parsed>> {
    let branches = Branches::find(text);
    let attempt = |single: &[usize]| -> Result<Option<(String, Tree)>> {
        let text = branches.join(text, single);
        let tree = tree(&text)?;
        Ok((!tree.root_node().has_error()).then_some((text, tree)))
    };
    let mut single = Vec::new();
    let mut best = attempt(&single)?;
    let several = branches.several();
    if best.is_none() && !several.is_empty() {
        single = several;
        best = attempt(&single)?;
        // Adds the others again, in halves.
        let mut open = vec![single.clone()];
        for _ in 0..TRIES {
            let Some(part) = open.pop().filter(|_| best.is_some()) else {
                break;
            };
            let rest = single.iter().filter(|i| !part.contains(i));
            let rest: Vec<usize> = rest.copied().collect();
            // All of them together are known to fail.
            let more = if rest.is_empty() {
                None
            } else {
                attempt(&rest)?
            };
            if more.is_some() {
                (best, single) = (more, rest);
            } else if part.len() > 1 {
                let (left, right) = part.split_at(part.len() / 2);
                open.extend([right.to_vec(), left.to_vec()]);
            }
        }
    }
    let unread = branches.unread(text, &single);
    Ok(best.map(|(text, tree)| Parsed {
        text,
        tree,
        branches,
        unread,
    }))
}

pub fn parse(text: &str) -> Result<File> {
    let text = text.trim_start_matches('\u{feff}');
    let Some(parsed) = parse_branches(text)? else {
        return Ok(File {
            broken: Some(first_error(tree(text)?.root_node())),
            ..Default::default()
        });
    };
    let source = Source {
        text: &parsed.text,
        branches: parsed.branches,
    };
    let mut file = File {
        unread: parsed.unread,
        ..Default::default()
    };
    source.collect(parsed.tree.root_node(), &mut file);
    Ok(file)
}

/// The types in a file and their members. Nothing if the file cannot be
/// parsed.
pub fn declarations(text: &str) -> Result<Option<Declarations>> {
    let Some(parsed) = parse_branches(text)? else {
        return Ok(None);
    };
    let source = Source {
        text: &parsed.text,
        branches: parsed.branches,
    };
    let mut found = Declarations::new();
    let mut open = vec![(parsed.tree.root_node(), String::new())];
    while let Some((node, owner)) = open.pop() {
        let name = source.field(node, "name").to_string();
        let inner = match node.kind() {
            "class_declaration"
            | "struct_declaration"
            | "record_declaration"
            | "interface_declaration"
            | "enum_declaration"
            | "delegate_declaration" => {
                found.insert((name.clone(), None));
                name
            }
            "method_declaration"
            | "property_declaration"
            | "enum_member_declaration"
            | "variable_declarator"
            | "event_declaration" => {
                found.insert((owner, Some(name)));
                continue;
            }
            "compilation_unit"
            | "namespace_declaration"
            | "file_scoped_namespace_declaration"
            | "declaration_list"
            | "enum_member_declaration_list"
            | "field_declaration"
            | "event_field_declaration"
            | "variable_declaration" => owner,
            // `record Price(decimal Value)`
            "parameter_list" => {
                let names = children_of_kind(node, "parameter").into_iter();
                let names = names.map(|p| source.field(p, "name").to_string());
                found.extend(names.map(|name| (owner.clone(), Some(name))));
                continue;
            }
            _ => continue,
        };
        open.extend(children(node).into_iter().map(|n| (n, inner.clone())));
    }
    Ok(Some(found))
}

/// A type, and its member if it is one.
pub type Declarations = BTreeSet<(String, Option<String>)>;

pub fn line(node: Node) -> u32 {
    u32::try_from(node.start_position().row + 1).unwrap_or(u32::MAX)
}

fn first_error(root: Node) -> Broken {
    // The innermost one. If that is still large, the parser has given up on
    // everything in it and the start of it says nothing.
    let mut found = None;
    let mut done = false;
    walk(root, &mut |node| {
        if done || !node.has_error() {
            return false;
        }
        if node.is_error() || node.is_missing() {
            found = Some(node);
        }
        done = found.is_some() && !children(node).iter().any(Node::has_error);
        !done
    });
    let small = found.filter(|n| n.start_position().row == n.end_position().row);
    Broken {
        line: small.map(line),
    }
}

/// Visits a node and all nodes below it in the order of the text. `visit`
/// tells whether to go into a node. This is not recursive, because a long
/// `a + b + c ...` is a very deep tree.
pub fn walk<'t>(node: Node<'t>, visit: &mut dyn FnMut(Node<'t>) -> bool) {
    let mut cursor = node.walk();
    loop {
        if visit(cursor.node()) && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return;
            }
        }
    }
}

pub fn children(node: Node) -> Vec<Node> {
    let mut cursor = node.walk();
    node.children(&mut cursor).collect()
}

pub fn children_of_kind<'t>(node: Node<'t>, kind: &str) -> Vec<Node<'t>> {
    let all = children(node).into_iter();
    all.filter(|child| child.kind() == kind).collect()
}

/// A value in an attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Value {
    /// `null`, `false` or an empty text: the same as if it was not there.
    Nothing,
    Something,
    /// A constant from elsewhere.
    Unknown,
}

pub struct Attribute<'t> {
    /// The last part of the name, without `Attribute` at the end.
    pub name: &'t str,
    /// Names, if they are given, and values.
    pub arguments: Vec<(Option<&'t str>, Node<'t>)>,
    line: u32,
    /// The position in the text.
    at: usize,
}

impl Attribute<'_> {
    pub fn is_test(&self) -> bool {
        const NAMES: [&str; 4] = ["Test", "TestCase", "TestCaseSource", "TestMethod"];
        // People derive their own: `WindowsFact`, `DataTestMethod`.
        NAMES.contains(&self.name)
            || ["Fact", "Theory", "TestMethod"]
                .iter()
                .any(|end| self.name.ends_with(end))
    }

    fn has_data(&self) -> bool {
        self.name == "TestCase"
            || ["Data", "DataRow", "Source"]
                .iter()
                .any(|end| self.name.ends_with(end))
    }

    /// Attributes that skip a test depending on where it runs.
    fn is_condition(&self) -> bool {
        // NUnit has `Platform`, MSTest `OSCondition` and `CICondition`.
        self.name == "Platform" || self.name.ends_with("Condition")
    }
}

/// Arguments that skip the test, in the three frameworks.
const SKIP_ARGUMENTS: [&str; 5] = [
    "Skip",
    "Ignore",
    "IgnoreReason",
    "IgnoreMessage",
    "Explicit",
];

/// Arguments of xUnit v3 that say when `Skip` counts.
const SKIP_CONDITIONS: [&str; 3] = ["SkipWhen", "SkipUnless", "SkipExceptions"];

/// NUnit: ends the test as passed, whatever comes after it.
const PASS: &str = "Assert.Pass()";

const IN_ASSERTIONS: [&str; 22] = [
    "Assert",
    "AreEqual",
    "AreSame",
    "Be",
    "BeFalse",
    "BeTrue",
    "Equal",
    "EqualTo",
    "False",
    "Is",
    "IsFalse",
    "IsNotNull",
    "IsNull",
    "IsTrue",
    "NotNull",
    "Null",
    "Same",
    "Should",
    "ShouldBe",
    "That",
    "True",
    "expected",
];

/// How an attribute skips a test.
enum Effect {
    None,
    Always(Skip),
    Sometimes(Skip),
}

pub struct Source<'s> {
    text: &'s str,
    branches: Branches,
}

impl<'s> Source<'s> {
    pub fn text(&self, node: Node) -> &'s str {
        self.text.get(node.byte_range()).unwrap_or_default()
    }

    /// The text without whitespace.
    pub fn solid(&self, node: Node) -> String {
        let text = self.text(node).chars();
        text.filter(|c| !c.is_whitespace()).collect()
    }

    /// `Equal` for `Xunit.Assert.Equal<int>`.
    pub fn last_name(&self, mut node: Node) -> &'s str {
        loop {
            let next = match node.kind() {
                "generic_name" => node.named_child(0),
                _ => node.child_by_field_name("name"),
            };
            match next {
                Some(next) => node = next,
                None => return self.text(node),
            }
        }
    }

    pub fn field(&self, node: Node, name: &str) -> &'s str {
        let field = node.child_by_field_name(name);
        field.map(|f| self.text(f)).unwrap_or_default()
    }

    /// Goes through the declarations, but not into the methods.
    fn collect(&self, root: Node, file: &mut File) {
        let mut open = vec![(root, String::new())];
        // A partial class can have its attributes on another part.
        let mut classes: BTreeMap<String, ClassSkips> = BTreeMap::new();
        let mut methods = Methods::new(self.has_static_assert(root));
        let mut positions = Vec::new();
        while let Some((node, class)) = open.pop() {
            let inner = match node.kind() {
                "global_attribute" => {
                    file.assembly.extend(self.assembly_skip(node));
                    continue;
                }
                "method_declaration" => {
                    let test = self.test(node, &class);
                    methods.add(self.method(node, &class), test.is_some());
                    if test.is_none() {
                        let name = self.field(node, "name").to_string();
                        file.methods.insert((class, name), line(node));
                    }
                    positions.extend(test.as_ref().map(|_| position(node)));
                    file.tests.extend(test);
                    continue;
                }
                "class_declaration" | "struct_declaration" | "record_declaration" => {
                    let name = self.field(node, "name");
                    let full = match class.as_str() {
                        "" => name.to_string(),
                        outer => format!("{outer}.{name}"),
                    };
                    let skips = self.class_skips(node);
                    let known = classes.entry(full.clone()).or_default();
                    known.off.extend(skips.off);
                    known.conditions.extend(skips.conditions);
                    full
                }
                "compilation_unit"
                | "namespace_declaration"
                | "file_scoped_namespace_declaration"
                | "declaration_list" => class,
                _ => continue,
            };
            let inside = children(node).into_iter().rev();
            open.extend(inside.map(|child| (child, inner.clone())));
        }
        let all = methods.tests.iter().zip(positions);
        for (test, (method, position)) in file.tests.iter_mut().zip(all) {
            test.checks = methods.checks(*method);
            let Some(skips) = classes.get(&test.class) else {
                continue;
            };
            for (at, skip) in &skips.off {
                match self.branches.divide(*at, position) {
                    true => test.conditions.push(skip.clone()),
                    false => _ = test.off.get_or_insert_with(|| skip.clone()),
                }
            }
            test.conditions.extend(skips.conditions.iter().cloned());
        }
    }

    pub fn attributes<'t>(&self, node: Node<'t>) -> Vec<Attribute<'t>>
    where
        's: 't,
    {
        let lists = children_of_kind(node, "attribute_list").into_iter();
        lists
            .flat_map(|list| children_of_kind(list, "attribute"))
            .map(|attribute| self.attribute(attribute))
            .collect()
    }

    fn attribute<'t>(&self, node: Node<'t>) -> Attribute<'t>
    where
        's: 't,
    {
        let name = self.last_name(node);
        let lists = children_of_kind(node, "attribute_argument_list").into_iter();
        let arguments = lists.flat_map(|list| children_of_kind(list, "attribute_argument"));
        Attribute {
            name: name.strip_suffix("Attribute").unwrap_or(name),
            arguments: arguments
                .filter_map(|argument| {
                    let name = argument.child_by_field_name("name");
                    let mut parts = children(argument).into_iter();
                    let value = parts.rfind(|p| p.is_named() && p.kind() != "comment")?;
                    let name = name.filter(|n| *n != value).map(|n| self.text(n));
                    Some((name, value))
                })
                .collect(),
            line: line(node),
            at: node.start_byte(),
        }
    }

    fn value(&self, mut node: Node) -> Value {
        loop {
            return match node.kind() {
                "parenthesized_expression" => match node.named_child(0) {
                    Some(inner) => {
                        node = inner;
                        continue;
                    }
                    None => Value::Unknown,
                },
                "null_literal" | "default_expression" => Value::Nothing,
                "boolean_literal" if self.text(node) == "false" => Value::Nothing,
                "string_literal" if self.text(node) == "\"\"" => Value::Nothing,
                "boolean_literal"
                | "string_literal"
                | "verbatim_string_literal"
                | "raw_string_literal"
                | "interpolated_string_expression" => Value::Something,
                // A text in several parts.
                "binary_expression" if self.text(node).contains('"') => Value::Something,
                _ => Value::Unknown,
            };
        }
    }

    /// What the attribute does to the test or class that it is on.
    fn effect(&self, attribute: &Attribute, on_class: bool) -> Effect {
        let name = attribute.name;
        let skip = |what: String| Skip {
            what,
            line: attribute.line,
            on_class,
        };
        let has = |wanted: &str| attribute.arguments.iter().any(|(n, _)| *n == Some(wanted));
        if name == "Ignore" || name == "Explicit" {
            return match has("Until") {
                true => Effect::Sometimes(skip(format!("`Until` in `[{name}]`"))),
                false => Effect::Always(skip(format!("`[{name}]`"))),
            };
        }
        if attribute.is_condition() {
            return Effect::Sometimes(skip(format!("`[{name}]`")));
        }
        for (argument, value) in &attribute.arguments {
            let Some(argument) = argument.filter(|a| SKIP_ARGUMENTS.contains(a)) else {
                continue;
            };
            let found = skip(format!("`{argument}` in `[{name}]`"));
            let condition = SKIP_CONDITIONS.iter().find(|c| has(c));
            return match (self.value(*value), condition) {
                (Value::Nothing, _) => continue,
                (Value::Something, None) => Effect::Always(found),
                (Value::Unknown, None) => Effect::Sometimes(found),
                (_, Some(c)) => Effect::Sometimes(skip(format!("`{c}` in `[{name}]`"))),
            };
        }
        Effect::None
    }

    fn assembly_skip(&self, node: Node) -> Option<Skip> {
        if !self.solid(node).starts_with("[assembly:") {
            return None;
        }
        let attributes = children_of_kind(node, "attribute").into_iter();
        attributes.map(|a| self.attribute(a)).find_map(|a| {
            ["Ignore", "Explicit"].contains(&a.name).then(|| Skip {
                what: format!("`[assembly: {}]`", a.name),
                line: a.line,
                on_class: false,
            })
        })
    }

    fn class_skips(&self, node: Node) -> ClassSkips {
        let attributes = self.attributes(node);
        // Each `TestFixture` is a run of its own, with its own arguments.
        let fixtures = attributes.iter().filter(|a| a.name == "TestFixture");
        let several = fixtures.count() > 1;
        let mut skips = ClassSkips::default();
        for attribute in &attributes {
            match self.effect(attribute, true) {
                Effect::None => {}
                Effect::Always(skip) if several && attribute.name == "TestFixture" => {
                    skips.conditions.push(skip);
                }
                Effect::Always(skip) => skips.off.push((attribute.at, skip)),
                Effect::Sometimes(skip) => skips.conditions.push(skip),
            }
        }
        skips
    }

    fn test(&self, node: Node, class: &str) -> Option<Test> {
        let attributes = self.attributes(node);
        if !attributes.iter().any(Attribute::is_test) {
            return None;
        }
        let mut test = Test {
            class: class.to_string(),
            name: self.field(node, "name").to_string(),
            parameters: node
                .child_by_field_name("parameters")
                .map(|p| self.solid(p))
                .unwrap_or_default(),
            line: line(node.child_by_field_name("name").unwrap_or(node)),
            words: Vec::new(),
            names: Vec::new(),
            off: None,
            conditions: Vec::new(),
            rows: Vec::new(),
            checks: Checks::default(),
        };
        for attribute in &attributes {
            let mut row = attribute.has_data().then(|| self.row(attribute));
            match self.effect(attribute, false) {
                Effect::None => {}
                Effect::Always(skip) if self.branches.divide(attribute.at, position(node)) => {
                    test.conditions.push(skip);
                }
                Effect::Always(skip) => match &mut row {
                    Some(row) => row.off = Some(skip),
                    None => test.off = Some(skip),
                },
                Effect::Sometimes(skip) => test.conditions.push(skip),
            }
            test.rows.extend(row);
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.body(body, position(node), &mut test);
        }
        Some(test)
    }

    fn row(&self, attribute: &Attribute) -> Row {
        let is_skip = |name: &Option<&str>| {
            name.is_some_and(|n| SKIP_ARGUMENTS.contains(&n) || SKIP_CONDITIONS.contains(&n))
        };
        let values = attribute.arguments.iter().filter(|(n, _)| !is_skip(n));
        let values: Vec<String> = values.map(|(_, v)| self.solid(*v)).collect();
        Row {
            data: format!("{}({})", attribute.name, values.join(",")),
            // `[AutoData]` and its like make up values for one run.
            single: ["TestCase", "DataRow"].contains(&attribute.name)
                || ["Inline", "Auto"]
                    .iter()
                    .any(|start| attribute.name.starts_with(start)),
            off: None,
        }
    }

    fn body(&self, body: Node, method: usize, test: &mut Test) {
        let certain = self.certain(body);
        walk(body, &mut |node| {
            if node.kind() == "comment" {
                return false;
            }
            if let Some((what, always)) = self.skip_in_body(node) {
                let skip = Skip {
                    what: format!("`{what}`"),
                    line: line(node),
                    on_class: false,
                };
                let is_certain = certain.contains(&node.id());
                if what == PASS && (!is_certain || certain.last() == Some(&node.id())) {
                    // It keeps nothing from running.
                    return true;
                }
                let sometimes = self.branches.divide(node.start_byte(), method);
                match always && is_certain && !sometimes {
                    true => test.off = test.off.take().or(Some(skip)),
                    false => test.conditions.push(skip),
                }
            }
            true
        });
        let words = self.words(body);
        test.words = words.within(body, false);
        test.names = words.within(body, true);
        test.names.dedup();
    }

    /// The names and values in the code. Names that only belong to assertions
    /// say nothing about what a test is for.
    pub fn words(&self, node: Node) -> Words {
        let mut words = Vec::new();
        walk(node, &mut |node| {
            let kind = node.kind();
            if node.child_count() > 0 && !kind.ends_with("string_literal") {
                return true;
            }
            let is_name = kind == "identifier";
            let is_value = kind.ends_with("_literal") || kind == "string_content";
            let text = self.text(node);
            if is_name && !IN_ASSERTIONS.contains(&text) || is_value {
                words.push((node.start_byte(), hash(text), is_name));
            }
            false
        });
        Words(words)
    }

    /// The calls and `throw` that are reached whenever the method runs: they
    /// stand alone in the body, and nothing before them can return.
    fn certain(&self, body: Node) -> Vec<usize> {
        let mut found = Vec::new();
        for statement in children(body).into_iter().filter(|n| n.is_named()) {
            if self.returns(statement) {
                break;
            }
            let mut node = statement;
            while ["expression_statement", "await_expression"].contains(&node.kind()) {
                match node.named_child(0) {
                    Some(inner) => node = inner,
                    None => break,
                }
            }
            found.push(node.id());
        }
        found
    }

    /// Whether the method can end in this statement.
    fn returns(&self, statement: Node) -> bool {
        let mut found = false;
        walk(statement, &mut |node| {
            found |= ["return_statement", "goto_statement"].contains(&node.kind());
            !found && !is_function(node)
        });
        found
    }

    /// A call that ends the test as skipped, and whether it always does.
    fn skip_in_body(&self, node: Node) -> Option<(String, bool)> {
        match node.kind() {
            "invocation_expression" => {
                let function = node.child_by_field_name("function")?;
                let receiver = function.child_by_field_name("expression")?;
                let (class, method) = (self.last_name(receiver), self.last_name(function));
                let always = match (class, method) {
                    ("Assert", "Ignore" | "Inconclusive" | "Skip" | "Pass") => true,
                    ("Assert", "SkipWhen" | "SkipUnless") | ("Assume", "That") => false,
                    // The package Xunit.SkippableFact.
                    ("Skip", "If" | "IfNot") => false,
                    _ => return None,
                };
                Some((format!("{class}.{method}()"), always))
            }
            "throw_statement" | "throw_expression" => {
                let thrown = node.named_child(0)?;
                let class = match thrown.kind() {
                    "object_creation_expression" => thrown.child_by_field_name("type")?,
                    "invocation_expression" => thrown
                        .child_by_field_name("function")?
                        .child_by_field_name("expression")?,
                    _ => return None,
                };
                let class = self.last_name(class);
                ["SkipException", "IgnoreException"]
                    .contains(&class)
                    .then(|| (format!("throw {class}"), true))
            }
            _ => None,
        }
    }
}

/// The words of a method in the order of the text: position, hash, and whether
/// it is a name. Assertions can be inside each other, and looking through the
/// tree again for each of them takes too long.
pub struct Words(Vec<(usize, u64, bool)>);

impl Words {
    /// The hashes of those in a part of the method, sorted.
    pub fn within(&self, node: Node, only_names: bool) -> Vec<u64> {
        let first = self.0.partition_point(|(at, ..)| *at < node.start_byte());
        let words = self.0[first..].iter();
        let words = words.take_while(|(at, ..)| *at < node.end_byte());
        let wanted = words.filter(|(.., is_name)| *is_name || !only_names);
        let mut words: Vec<u64> = wanted.map(|(_, hash, _)| *hash).collect();
        words.sort_unstable();
        words
    }
}

/// Only used to compare texts within one run.
pub fn hash(text: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// Where a method is in the text. Its attributes can be in branches of `#if`,
/// so its name counts.
fn position(method: Node) -> usize {
    let name = method.child_by_field_name("name");
    name.unwrap_or(method).start_byte()
}

fn is_function(node: Node) -> bool {
    [
        "lambda_expression",
        "anonymous_method_expression",
        "local_function_statement",
    ]
    .contains(&node.kind())
}

#[derive(Default)]
struct ClassSkips {
    /// With their positions in the text.
    off: Vec<(usize, Skip)>,
    conditions: Vec<Skip>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tests(text: &str) -> Vec<Test> {
        let file = parse(text).unwrap();
        assert_eq!(file.broken, None, "{text}");
        file.tests
    }

    #[test]
    fn code_is_what_is_left_without_comments_and_usings() {
        let text = "// a\nglobal using A;\nusing B = C.D; /* b */\nclass E\n{\n    /// <c/>\n    string f = \"// using G;\"; // d\n}\n";
        let code = code_only(text).unwrap().unwrap();
        let solid: String = code.split_whitespace().collect();
        assert_eq!(solid, "classE{stringf=\"//usingG;\";}");
        // What is in no branch of the compiler stays as it is.
        let directives = "#if X\n// a\n#endif\nclass A { }\n";
        let code = code_only(directives).unwrap().unwrap();
        assert!(code.contains("#if X") && code.contains("#endif"), "{code}");
        assert_eq!(code_only("class {").unwrap(), None);
    }

    /// The only test in a class with this text.
    fn only(text: &str) -> Test {
        let mut all = tests(&format!("class C {{ {text} }}"));
        assert_eq!(all.len(), 1, "{text}");
        all.remove(0)
    }

    #[test]
    fn finds_tests_by_their_attributes() {
        let text = "
            namespace A.B;
            public class C<T> {
                [Fact] public void Xunit() { }
                [Trait(\"a\", \"b\"), Xunit.TheoryAttribute] public void Full(int a, string b) { }
                [WindowsFact] public async Task Derived() => await X();
                [Obsolete] public void NoTest() { }
                public void Helper() { [Fact] void Local() { } }
                record R { [DataTestMethod] public void Mstest<U>() { } }
                #if NET8_0
                [TestCase(1)]
                #else
                [Test]
                #endif
                public void Nunit() { }
            }";
        let found = tests(text);
        let names: Vec<String> = found.iter().map(Test::full_name).collect();
        assert_eq!(
            names,
            ["C.Xunit", "C.Full", "C.Derived", "C.R.Mstest", "C.Nunit"]
        );
        assert_eq!(found[1].parameters, "(inta,stringb)");
    }

    #[test]
    fn a_very_deep_expression_is_no_problem() {
        let sum = vec!["\"text\""; 30_000].join(" + ");
        let test = only(&format!("[Fact] void M() {{ var x = {sum}; }}"));
        assert_eq!(test.words.len(), 30_001);
    }

    #[test]
    fn tells_where_the_first_error_is() {
        let broken = |text: &str| parse(text).unwrap().broken;
        let at = |line| Some(Broken { line });
        let conflict = "class C {\n  void M() { }\n<<<<<<< HEAD\n  int a;\n}\nclass D { int = ; }";
        assert_eq!(broken(conflict), at(Some(3)));
        // Here the parser gives up on the whole file.
        assert_eq!(broken("class C {\n  void M() { }\n"), at(None));
        for fine in ["class C {\n  void M() { }\n}", "\u{feff}class C { }", ""] {
            assert_eq!(broken(fine), None, "{fine:?}");
        }
    }

    #[test]
    fn reads_what_skips_a_test() {
        for (attribute, always) in [
            ("Fact(Skip = \"x\")", true),
            ("Fact(Skip = @\"x\")", true),
            ("Fact(Skip = \"a\" + B)", true),
            ("Fact(Skip = (\"x\"))", true),
            ("Fact(Skip = $\"{nameof(X)}\")", true),
            ("Fact(Explicit = true)", true),
            ("Test, Ignore", true),
            ("Test, ExplicitAttribute(\"x\")", true),
            ("Fact(Skip = X)", false),
            ("Fact(Skip = \"x\", SkipWhen = \"Y\")", false),
            ("Test, Ignore(\"x\", Until = \"2031-01-01\")", false),
            ("Test, Platform(\"Win\")", false),
            ("TestMethod, CICondition", false),
        ] {
            let test = only(&format!("[{attribute}] void M() {{ }}"));
            assert_eq!(test.off.is_some(), always, "{attribute}");
            assert_eq!(test.conditions.len(), usize::from(!always), "{attribute}");
        }
        for attribute in [
            "Fact",
            "Fact(Skip = null)",
            "Fact(Skip = \"\")",
            "Fact(Explicit = false)",
            "Fact, Trait(\"Skip\", \"Ignore\")",
            "Test(Description = \"Ignore\")",
        ] {
            let test = only(&format!("[{attribute}] void M() {{ }}"));
            assert_eq!((test.off, test.conditions), (None, vec![]), "{attribute}");
        }
    }

    #[test]
    fn reads_calls_that_skip_a_test() {
        for (body, always) in [
            ("{ Assert.Ignore(); }", true),
            (
                "{ var x = 1; NUnit.Framework.Assert.Inconclusive(\"x\"); }",
                true,
            ),
            ("=> Assert.Skip(\"x\");", true),
            ("{ throw new SkipException(\"x\"); }", true),
            ("{ throw SkipException.ForSkip(\"x\"); }", true),
            ("{ F(() => { return 1; }); Assert.Ignore(); }", true),
            ("{ if (x) return; Assert.Ignore(); }", false),
            ("{ if (x) { Assert.Ignore(); } }", false),
            ("{ F(() => Assert.Ignore()); }", false),
            ("{ var y = x ?? throw new IgnoreException(\"x\"); }", false),
            ("{ Assert.SkipWhen(x, \"y\"); }", false),
            ("{ Assert.Pass(); Assert.That(x); }", true),
            ("{ Assume.That(x); }", false),
        ] {
            let test = only(&format!("[Fact] void M() {body}"));
            assert_eq!(test.off.is_some(), always, "{body}");
            assert_eq!(test.conditions.len(), usize::from(!always), "{body}");
        }
        for body in [
            "{ list.Skip(1); }",
            "{ map.Ignore(); }",
            "{ /* Assert.Ignore(); */ }",
        ] {
            let test = only(&format!("[Fact] void M() {body}"));
            assert_eq!((test.off, test.conditions), (None, vec![]), "{body}");
        }
    }
}
