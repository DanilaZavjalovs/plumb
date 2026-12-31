use super::Rule;
use crate::finding::Finding;
use crate::git::ChangeSet;
use crate::policy::{Policy, Protected};
use anyhow::{Context, Result};
use globset::{GlobBuilder, GlobMatcher};

/// Flags any change under a path the policy marks as needing a named owner.
pub struct ProtectedPaths {
    entries: Vec<(GlobMatcher, Protected)>,
}

impl ProtectedPaths {
    pub fn new(policy: &Policy) -> Result<Self> {
        let mut entries = Vec::new();
        for p in &policy.protected {
            let glob = GlobBuilder::new(&p.path)
                .case_insensitive(true)
                .build()
                .with_context(|| format!("invalid glob `{}` in policy", p.path))?;
            entries.push((glob.compile_matcher(), p.clone()));
        }
        Ok(Self { entries })
    }
}

impl Rule for ProtectedPaths {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out = Vec::new();
        for file in &changes.files {
            for (matcher, p) in &self.entries {
                // `libs/sub` and `libs/sub/**` both cover a submodule there.
                let folder = file.folder();
                if matcher.is_match(&file.path) || folder.is_some_and(|f| matcher.is_match(f)) {
                    let reason = p
                        .reason
                        .as_deref()
                        .map(|r| format!(": {r}"))
                        .unwrap_or_default();
                    out.push(Finding::new(
                        "protected-path",
                        "protected-path",
                        p.severity,
                        file.path.clone(),
                        None,
                        Some(p.path.clone()),
                        format!(
                            "file {} in a protected area (owner: {}){}",
                            file.status.verb(),
                            p.owner,
                            reason
                        ),
                    ));
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::Severity;
    use crate::git::{ChangedFile, Status};

    fn changes(paths: &[&str]) -> ChangeSet {
        ChangeSet {
            files: paths
                .iter()
                .map(|p| ChangedFile {
                    status: Status::Modified,
                    path: p.to_string(),
                    repository: false,
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn flags_protected_paths_case_insensitively() {
        let policy: Policy = toml::from_str(
            "[[protected]]\npath = \"src/Pricing/**\"\nowner = \"Head of Pricing\"\n",
        )
        .unwrap();
        let rule = ProtectedPaths::new(&policy).unwrap();
        let f = rule
            .check(&changes(&[
                "src/Pricing/Motor/Rates.cs",
                "src/pricing/x.cs",
                "src/Claims/a.cs",
            ]))
            .unwrap();
        assert_eq!(f.len(), 2);
        assert_eq!(f[0].severity, Severity::Warning);
        assert!(f[0].message.contains("Head of Pricing"));
    }

    /// Documented in the README; policies rely on it.
    #[test]
    fn a_single_star_also_covers_nested_directories() {
        let policy: Policy =
            toml::from_str("[[protected]]\npath = \"src/*.cs\"\nowner = \"Me\"\n").unwrap();
        let rule = ProtectedPaths::new(&policy).unwrap();
        let f = rule
            .check(&changes(&["src/a.cs", "src/x/y/b.cs", "src/a.md", "a.cs"]))
            .unwrap();
        let files: Vec<_> = f.iter().map(|f| f.file.as_str()).collect();
        assert_eq!(files, ["src/a.cs", "src/x/y/b.cs"]);
    }

    #[test]
    fn empty_policy_flags_nothing() {
        let rule = ProtectedPaths::new(&Policy::default()).unwrap();
        assert!(rule
            .check(&changes(&["src/Pricing/a.cs"]))
            .unwrap()
            .is_empty());
    }
}
