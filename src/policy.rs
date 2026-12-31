use crate::finding::Severity;
use crate::git::ChangeSet;
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::Path;

const POLICY_FILE: &str = "plumb.toml";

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
        let policy: Policy = toml::from_str(text).context("invalid plumb.toml")?;
        Ok(Self {
            policy,
            source,
            sha256: Some(hex(&Sha256::digest(text.as_bytes()))),
        })
    }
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
        return LoadedPolicy::parse(&text, "explicit");
    }
    if let Some(text) = changes.read_old(POLICY_FILE)? {
        return LoadedPolicy::parse(&text, "base");
    }
    let path = changes.root.join(POLICY_FILE);
    if path.exists() {
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        return LoadedPolicy::parse(&text, "worktree");
    }
    Ok(LoadedPolicy::none())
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
    fn rejects_unknown_keys() {
        let r = LoadedPolicy::parse(
            "[[protected]]\npath = \"a\"\nowner = \"b\"\nsevrity = \"error\"\n",
            "explicit",
        );
        assert!(r.is_err());
    }
}
