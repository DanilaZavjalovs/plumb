use crate::finding::Severity;
use crate::git::ChangeSet;
use crate::rules;
use crate::waiver::{self, one_line, Waiver};
use anyhow::{bail, Context, Result};
use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Write};
use std::path::Path;
use toml::Spanned;

pub const POLICY_FILE: &str = "plumb.toml";

/// What `plumb init` writes: every setting, but as a comment.
const TEMPLATE: &str = include_str!("../plumb.example.toml");

/// Values of [`LoadedPolicy::source`].
pub const EXPLICIT: &str = "explicit";
pub const FROM_WORKTREE: &str = "worktree";
pub const FROM_BASE: &str = "base";

/// Unknown keys are rejected on purpose: a typo in a gate's policy
/// must fail loudly, not silently disable a rule.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    /// Areas of the codebase that need sign-off from a named owner.
    #[serde(default)]
    pub protected: Vec<Protected>,

    /// Settings for the `nuget-package` rule.
    #[serde(default)]
    pub nuget: Nuget,

    /// Settings for the `migration-edited` rule.
    #[serde(default)]
    pub migrations: Migrations,

    /// Settings for the command `plumb prove`.
    #[serde(default)]
    pub prove: Option<Prove>,

    /// Findings that somebody has accepted for a limited time.
    #[serde(default)]
    pub waiver: Vec<Spanned<Waiver>>,
}

/// Whether a path is the policy of the repository. On Windows and macOS
/// `Plumb.toml` is the same file.
pub fn is_policy_file(path: &str) -> bool {
    path.eq_ignore_ascii_case(POLICY_FILE)
}

/// A glob of the policy, matched without regard to case against paths from
/// the repository root. `*` also matches `/`.
pub fn glob(pattern: &str) -> Result<GlobMatcher> {
    let glob = GlobBuilder::new(pattern)
        .case_insensitive(true)
        .build()
        .with_context(|| format!("invalid glob `{pattern}` in policy"))?;
    Ok(glob.compile_matcher())
}

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Migrations {
    /// Globs of files that are migrations, besides those that plumb
    /// recognizes by itself.
    #[serde(default)]
    pub paths: Vec<String>,
    /// Globs of files that the rule must not look at.
    #[serde(default)]
    pub exclude: Vec<String>,
}

/// Commands are lists of arguments: no shell is involved.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prove {
    /// Runs the tests and writes TRX or JUnit XML reports to `{results}`.
    #[serde(default)]
    pub command: Vec<String>,
    /// Globs of the files that belong to the tests.
    #[serde(default)]
    pub tests: Vec<String>,
    /// Runs before the tests, for example to install dependencies.
    #[serde(default)]
    pub setup: Vec<String>,
    /// For the setup and the tests of one run together.
    #[serde(default)]
    pub timeout_minutes: Option<f64>,
}

/// Package IDs are compared case-insensitively, like NuGet does.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Nuget {
    /// Approved packages: new ones are reported as info, and the look-alike
    /// and "new package" checks are skipped for them.
    #[serde(default)]
    pub allow: Vec<String>,
    /// Packages that must not be added or changed (error).
    #[serde(default)]
    pub block: Vec<String>,
    /// Extra IDs for the look-alike check, typically your internal packages:
    /// a new package that imitates one of them is reported. Entries are
    /// never reported themselves.
    #[serde(default)]
    pub watch: Vec<String>,
    /// Approved package sources (URLs or folders) for the `nuget-source`
    /// rule. When this list is set, any other new source is an error.
    #[serde(default)]
    pub allowed_sources: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Protected {
    /// Glob, matched case-insensitively against repo-relative paths.
    pub path: String,
    pub owner: String,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default = "default_severity")]
    pub severity: Severity,
}

fn default_severity() -> Severity {
    Severity::Warning
}

pub struct LoadedPolicy {
    pub policy: Policy,
    /// "explicit", "base", "worktree" or "none" (recorded in the evidence report).
    pub source: &'static str,
    pub sha256: Option<String>,
}

impl LoadedPolicy {
    pub fn none() -> Self {
        Self {
            policy: Policy::default(),
            source: "none",
            sha256: None,
        }
    }

    pub fn parse(text: &str, source: &'static str) -> Result<Self> {
        let policy = read(text).context("invalid plumb.toml")?;
        Ok(Self {
            policy,
            source,
            sha256: Some(hex(&Sha256::digest(text.as_bytes()))),
        })
    }
}

fn read(text: &str) -> Result<Policy> {
    let policy: Policy = toml::from_str(text)?;
    waiver::validate(&policy.waiver, text)?;
    Ok(policy)
}

/// What is wrong with a policy, without the values that are in it.
pub struct Mistake {
    pub line: Option<u32>,
    pub message: String,
}

/// Reads a policy that is not used for this run, as thoroughly as a run with
/// it would.
pub fn examine(text: &str) -> Result<Policy, Mistake> {
    let result = read(text).and_then(|policy| rules::all(&policy, FROM_BASE).map(|_| policy));
    result.map_err(|error| {
        let parser = error.downcast_ref::<toml::de::Error>();
        let line = parser
            .and_then(|e| e.span())
            .map(|s| line_at(text, s.start));
        let message = match parser {
            Some(e) => one_line(&without_values(e.message())),
            None => format!("{error:#}"),
        };
        Mistake { line, message }
    })
}

/// The parser repeats a value of the wrong type in double quotes. That could
/// be a source URL with a password.
fn without_values(message: &str) -> String {
    match (message.find('"'), message.rfind('"')) {
        (Some(from), Some(to)) if from < to => {
            format!("{}\"...\"{}", &message[..from], &message[to + 1..])
        }
        _ => message.to_string(),
    }
}

/// Number of the line with this byte, from 1.
pub fn line_at(text: &str, byte: usize) -> u32 {
    let before = text.as_bytes().iter().take(byte);
    before.filter(|b| **b == b'\n').count() as u32 + 1
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Order: `--policy <file>`, then the file at the merge-base commit, then the
/// working tree. Reading from the merge-base means a change cannot weaken the
/// policy it is being checked against.
pub fn load(changes: &ChangeSet, explicit: Option<&Path>) -> Result<LoadedPolicy> {
    if let Some(p) = explicit {
        let text = std::fs::read_to_string(p)
            .with_context(|| format!("cannot read policy file {}", p.display()))?;
        return LoadedPolicy::parse(&text, EXPLICIT);
    }
    if let Some(text) = changes.read_old(POLICY_FILE)? {
        return LoadedPolicy::parse(&text, FROM_BASE);
    }
    let path = changes.root.join(POLICY_FILE);
    if path.exists() {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        return LoadedPolicy::parse(&text, FROM_WORKTREE);
    }
    Ok(LoadedPolicy::none())
}

/// Creates the policy file from the template, but never touches one that is
/// there, whatever it is.
pub fn create(root: &Path) -> Result<()> {
    let path = root.join(POLICY_FILE);
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path);
    match file {
        Ok(mut file) => file.write_all(TEMPLATE.as_bytes()),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            bail!(
                "{POLICY_FILE} already exists in {}; it was not changed",
                root.display()
            )
        }
        Err(e) => Err(e),
    }
    .with_context(|| format!("cannot write {}", path.display()))
}

/// Only the policy at the merge-base commit, for settings that say what to
/// run: the change itself must not decide that.
pub fn load_from_base(changes: &ChangeSet) -> Result<LoadedPolicy> {
    match changes.read_old(POLICY_FILE)? {
        Some(text) => LoadedPolicy::parse(&text, FROM_BASE),
        None => Ok(LoadedPolicy::none()),
    }
}

/// Whether the plumb.toml in the working copy has settings for `prove`. They
/// are never used; this is for a helpful message.
pub fn working_copy_has_prove(changes: &ChangeSet) -> bool {
    std::fs::read_to_string(changes.root.join(POLICY_FILE))
        .ok()
        .and_then(|text| toml::from_str::<Policy>(&text).ok())
        .is_some_and(|policy| policy.prove.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_minimal_policy_with_defaults() {
        let l = LoadedPolicy::parse(
            "[[protected]]\npath = \"src/**\"\nowner = \"Me\"\n",
            "explicit",
        )
        .unwrap();
        assert_eq!(l.policy.protected.len(), 1);
        assert_eq!(l.policy.protected[0].severity, Severity::Warning);
        assert_eq!(l.sha256.as_ref().unwrap().len(), 64);
    }

    #[test]
    fn parses_nuget_section() {
        let l = LoadedPolicy::parse(
            "[nuget]\nallow = [\"Contoso.Core\"]\nblock = [\"Evil.Pkg\"]\n",
            "explicit",
        )
        .unwrap();
        assert_eq!(l.policy.nuget.allow, vec!["Contoso.Core"]);
        assert_eq!(l.policy.nuget.block, vec!["Evil.Pkg"]);
    }

    #[test]
    fn parses_watch_and_allowed_sources() {
        let l = LoadedPolicy::parse(
            "[nuget]\nwatch = [\"Contoso.Pricing\"]\nallowed_sources = [\"https://api.nuget.org/v3/index.json\"]\n",
            "explicit",
        )
        .unwrap();
        assert_eq!(l.policy.nuget.watch, vec!["Contoso.Pricing"]);
        assert_eq!(l.policy.nuget.allowed_sources.len(), 1);
    }

    #[test]
    fn nuget_section_is_optional_and_strict() {
        let l = LoadedPolicy::parse("", "explicit").unwrap();
        assert!(l.policy.nuget.allow.is_empty() && l.policy.nuget.block.is_empty());
        assert!(LoadedPolicy::parse("[nuget]\nalow = []\n", "explicit").is_err());
    }

    #[test]
    fn parses_migrations_section() {
        let text = "[migrations]\npaths = [\"db/*.sql\"]\nexclude = [\"old/**\"]\n";
        let l = LoadedPolicy::parse(text, "explicit").unwrap();
        assert_eq!(l.policy.migrations.paths, vec!["db/*.sql"]);
        assert_eq!(l.policy.migrations.exclude, vec!["old/**"]);
        assert!(LoadedPolicy::parse("[migrations]\npath = []\n", "explicit").is_err());
    }

    #[test]
    fn parses_prove_section() {
        let text =
            "[prove]\ncommand = [\"a\", \"{results}\"]\ntests = [\"t/**\"]\ntimeout_minutes = 15\n";
        let prove = LoadedPolicy::parse(text, "base").unwrap().policy.prove;
        let prove = prove.unwrap();
        assert_eq!(prove.command, ["a", "{results}"]);
        assert_eq!(prove.timeout_minutes, Some(15.0));
        assert!(prove.setup.is_empty());
        assert!(LoadedPolicy::parse("[prove]\ncommand = \"a\"\n", "base").is_err());
        assert!(LoadedPolicy::parse("[prove]\ntest = []\n", "base").is_err());
        assert!(LoadedPolicy::parse("", "base")
            .unwrap()
            .policy
            .prove
            .is_none());
    }

    #[test]
    fn the_template_changes_nothing_until_it_is_edited() {
        let policy = examine(TEMPLATE).map_err(|m| m.message).unwrap();
        assert!(policy.protected.is_empty() && policy.waiver.is_empty());
        assert!(policy.prove.is_none() && policy.nuget.block.is_empty());
        let active = |l: &&str| !l.trim().is_empty() && !l.starts_with('#');
        assert_eq!(TEMPLATE.lines().find(active), None);
    }

    #[test]
    fn every_example_in_the_template_works() {
        let setting = |line: &str| match line.strip_prefix('#') {
            Some(rest) if !rest.is_empty() && !rest.starts_with(' ') => format!("{rest}\n"),
            _ => "\n".to_string(),
        };
        let text: String = TEMPLATE.lines().map(setting).collect();
        let policy = examine(&text).map_err(|m| m.message).unwrap();
        assert_eq!(policy.protected.len(), 2);
        assert_eq!(policy.waiver.len(), 2);
        let nuget = &policy.nuget;
        for list in [
            &nuget.allow,
            &nuget.block,
            &nuget.watch,
            &nuget.allowed_sources,
        ] {
            assert_eq!(list.len(), 1);
        }
        assert_eq!(policy.migrations.paths.len(), 1);
        assert_eq!(policy.migrations.exclude.len(), 1);
        assert_eq!(policy.prove.unwrap().timeout_minutes, Some(15.0));
    }

    #[test]
    fn rejects_unknown_keys() {
        let r = LoadedPolicy::parse(
            "[[protected]]\npath = \"a\"\nowner = \"b\"\nsevrity = \"error\"\n",
            "explicit",
        );
        assert!(r.is_err());
    }
}
