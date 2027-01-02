//! Reads test reports: TRX (`dotnet test --logger trx`) and JUnit XML, which
//! most other test tools can write.
//!
//! The exit code of a test run is not enough: it does not tell a failed test
//! from a failed build, nor which test has failed.

use crate::git::decode;
use anyhow::{Context, Result};
use roxmltree::{Document, Node};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// In the order in which the results of one test are put together: with a
/// failed row the test has failed, whatever the other rows did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Skipped,
    Passed,
    /// Neither: aborted, inconclusive, or something plumb does not know.
    Unclear,
    Failed,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Skipped => "skipped",
            Outcome::Passed => "passed",
            Outcome::Unclear => "unclear",
            Outcome::Failed => "failed",
        }
    }
}

/// A test method. All rows of a parameterized test are one test.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct TestId {
    pub class: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub outcome: Outcome,
    /// The source file, if the report names it (some JUnit reports).
    pub file: Option<String>,
}

pub type Results = BTreeMap<TestId, TestResult>;

/// All reports in a folder and below, or `None` if there is not one.
pub fn read(folder: &Path) -> Result<Option<Results>> {
    let mut files = Vec::new();
    find(folder, &mut files)?;
    files.sort();
    let mut all = Results::new();
    let mut is_report = false;
    for file in files {
        let bytes = std::fs::read(&file)
            .with_context(|| format!("cannot read the test report {}", file.display()))?;
        is_report |= parse(&decode(&bytes), &mut all).with_context(|| {
            let name = file.file_name().unwrap_or_default();
            format!("cannot read the test report {}", name.to_string_lossy())
        })?;
    }
    Ok(is_report.then_some(all))
}

fn find(folder: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    let context = || format!("cannot read {}", folder.display());
    for entry in std::fs::read_dir(folder).with_context(context)? {
        let entry = entry.with_context(context)?;
        let path = entry.path();
        // A link is neither, so there is no way out of the folder.
        let kind = entry.file_type().with_context(context)?;
        let extension = path.extension().unwrap_or_default().to_ascii_lowercase();
        if kind.is_dir() {
            find(&path, out)?;
        } else if kind.is_file() && (extension == "trx" || extension == "xml") {
            out.push(path);
        }
    }
    Ok(())
}

/// Adds the tests of one report; `false` if this is some other XML file.
fn parse(text: &str, all: &mut Results) -> Result<bool> {
    let document = Document::parse(text.trim_start_matches('\u{feff}'))?;
    let root = document.root_element();
    match root.tag_name().name() {
        "TestRun" => trx(root, all),
        "testsuites" | "testsuite" => junit(root, all),
        _ => return Ok(false),
    }
    Ok(true)
}

fn elements<'a, 'i>(root: Node<'a, 'i>, name: &'static str) -> impl Iterator<Item = Node<'a, 'i>> {
    root.descendants().filter(move |n| n.has_tag_name_any(name))
}

trait AnyNamespace {
    fn has_tag_name_any(&self, name: &str) -> bool;
}

impl AnyNamespace for Node<'_, '_> {
    fn has_tag_name_any(&self, name: &str) -> bool {
        self.is_element() && self.tag_name().name() == name
    }
}

fn add(all: &mut Results, id: TestId, outcome: Outcome, file: Option<&str>) {
    let result = all.entry(id).or_insert(TestResult {
        outcome,
        file: file.map(String::from),
    });
    result.outcome = result.outcome.max(outcome);
}

/// The results are in one list and the names of the methods in another.
fn trx(root: Node, all: &mut Results) {
    let methods: HashMap<&str, (&str, &str)> = elements(root, "UnitTest")
        .filter_map(|test| {
            let method = test.children().find(|n| n.has_tag_name_any("TestMethod"))?;
            let names = (method.attribute("className")?, method.attribute("name")?);
            Some((test.attribute("id")?, names))
        })
        .collect();
    for result in elements(root, "UnitTestResult") {
        let id = result.attribute("testId").unwrap_or_default();
        let Some((class, name)) = methods.get(id) else {
            continue;
        };
        let outcome = match result.attribute("outcome") {
            Some("Passed") => Outcome::Passed,
            // The writer leaves out `Error`, which is its default value.
            Some("Failed" | "Error" | "Timeout") | None => Outcome::Failed,
            Some("NotExecuted" | "NotRunnable" | "Pending") => Outcome::Skipped,
            Some(_) => Outcome::Unclear,
        };
        add(all, test_id(class, name), outcome, None);
    }
}

fn junit(root: Node, all: &mut Results) {
    for case in elements(root, "testcase") {
        let has = |name: &str| case.children().any(|n| n.has_tag_name_any(name));
        let outcome = if has("failure") || has("error") {
            Outcome::Failed
        } else if has("skipped") {
            Outcome::Skipped
        } else {
            Outcome::Passed
        };
        let class = case.attribute("classname").unwrap_or_default();
        let name = case.attribute("name").unwrap_or_default();
        // Some writers repeat the class: `Shop.PriceTests.Rounds(x: 1)`.
        let name = match name.strip_prefix(class) {
            Some(rest) if !class.is_empty() => rest.strip_prefix('.').unwrap_or(name),
            _ => name,
        };
        add(all, test_id(class, name), outcome, case.attribute("file"));
    }
}

fn test_id(class: &str, name: &str) -> TestId {
    TestId {
        class: class.to_string(),
        name: without_arguments(name).to_string(),
    }
}

/// `Rounds(x: 1)` and `test_rounds[1-2]` are rows of one test. A name that is
/// a sentence, as in JavaScript, stays as it is.
fn without_arguments(name: &str) -> &str {
    match name.find(['(', '[']) {
        Some(at) if at > 0 && !name[..at].contains(char::is_whitespace) => &name[..at],
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn results(text: &str) -> Vec<(String, String, Outcome)> {
        let mut all = Results::new();
        assert!(parse(text, &mut all).unwrap());
        all.into_iter()
            .map(|(id, r)| (id.class, id.name, r.outcome))
            .collect()
    }

    fn row(class: &str, name: &str, outcome: Outcome) -> (String, String, Outcome) {
        (class.to_string(), name.to_string(), outcome)
    }

    #[test]
    fn reads_trx() {
        let result = |id: &str, outcome: &str| {
            format!("<UnitTestResult testId=\"{id}\" testName=\"shown\" {outcome}/>")
        };
        let test = |id: &str, name: &str| {
            format!("<UnitTest name=\"shown\" id=\"{id}\"><Execution id=\"e\"/><TestMethod codeBase=\"a.dll\" className=\"A.B\" name=\"{name}\"/></UnitTest>")
        };
        let text = format!(
            "\u{feff}<?xml version=\"1.0\"?><TestRun xmlns=\"http://microsoft.com/schemas/VisualStudio/TeamTest/2010\"><Results>{}{}{}{}{}{}{}</Results><TestDefinitions>{}{}{}{}{}{}</TestDefinitions></TestRun>",
            result("1", "outcome=\"Passed\""),
            result("2", "outcome=\"Failed\""),
            result("3", "outcome=\"Passed\""),
            result("4", "outcome=\"NotExecuted\""),
            result("5", "outcome=\"Aborted\""),
            result("6", ""),
            result("unknown", "outcome=\"Failed\""),
            test("1", "Row(1)"),
            test("2", "Row(2)"),
            test("3", "Passes"),
            test("4", "Skipped"),
            test("5", "Crashed"),
            test("6", "Error"),
        );
        let want = [
            row("A.B", "Crashed", Outcome::Unclear),
            row("A.B", "Error", Outcome::Failed),
            row("A.B", "Passes", Outcome::Passed),
            row("A.B", "Row", Outcome::Failed),
            row("A.B", "Skipped", Outcome::Skipped),
        ];
        assert_eq!(results(&text), want);
    }

    #[test]
    fn reads_junit() {
        let text = "<testsuites><testsuite><testcase classname=\"tests.test_a\" name=\"test_x[1]\"/>\
            <testcase classname=\"tests.test_a\" name=\"test_y\"><failure/></testcase>\
            <testcase classname=\"tests.test_a\" name=\"test_z\"><skipped/></testcase></testsuite>\
            <testsuite><testcase classname=\"src/a.test.ts\" name=\"sum &gt; adds (fast)\"/>\
            <testcase classname=\"A.B\" name=\"A.B.C(x: 1)\"><error/></testcase></testsuite></testsuites>";
        let want = [
            row("A.B", "C", Outcome::Failed),
            row("src/a.test.ts", "sum > adds (fast)", Outcome::Passed),
            row("tests.test_a", "test_x", Outcome::Passed),
            row("tests.test_a", "test_y", Outcome::Failed),
            row("tests.test_a", "test_z", Outcome::Skipped),
        ];
        assert_eq!(results(text), want);
    }

    #[test]
    fn a_skipped_row_does_not_hide_the_others() {
        let text = "<testsuite><testcase classname=\"A\" name=\"x[1]\"><skipped/></testcase>\
            <testcase classname=\"A\" name=\"x[2]\"/></testsuite>";
        assert_eq!(results(text), [row("A", "x", Outcome::Passed)]);
    }

    #[test]
    fn a_folder_without_a_report_is_not_an_empty_report() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read(dir.path()).unwrap().is_none());
        std::fs::write(dir.path().join("coverage.xml"), "<coverage/>").unwrap();
        std::fs::write(dir.path().join("log.txt"), "text").unwrap();
        assert!(read(dir.path()).unwrap().is_none());
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/b.TRX"), "<TestRun/>").unwrap();
        assert!(read(dir.path()).unwrap().is_some_and(|r| r.is_empty()));
        // Cut off, for example because the test run has crashed.
        std::fs::write(dir.path().join("a/c.trx"), "<TestRun>").unwrap();
        assert!(read(dir.path()).is_err());
    }
}
