use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::ChangeSet;
use anyhow::Result;

struct Pattern {
    /// Trailing `/` means "any file under this directory". Otherwise it is a
    /// file path suffix. Both match at any depth (monorepo friendly).
    path: &'static str,
    severity: Severity,
    why: &'static str,
}

/// First match wins, so keep specific patterns before general ones.
const PATTERNS: &[Pattern] = &[
    Pattern {
        path: ".claude/",
        severity: Severity::Error,
        why: "agent settings and hooks can grant permissions or run commands on this machine",
    },
    Pattern {
        path: ".mcp.json",
        severity: Severity::Error,
        why: "MCP server config can launch arbitrary commands",
    },
    Pattern {
        path: ".cursor/mcp.json",
        severity: Severity::Error,
        why: "MCP server config can launch arbitrary commands",
    },
    Pattern {
        path: ".cursor/",
        severity: Severity::Warning,
        why: "editor/agent rules steer what the agent does",
    },
    Pattern {
        path: ".vscode/tasks.json",
        severity: Severity::Error,
        why: "tasks can run commands automatically when the folder is opened",
    },
    Pattern {
        path: ".github/workflows/",
        severity: Severity::Error,
        why: "CI workflows run with repository secrets and permissions",
    },
    Pattern {
        path: ".gitlab-ci.yml",
        severity: Severity::Error,
        why: "CI pipelines run with project secrets and permissions",
    },
    Pattern {
        path: ".npmrc",
        severity: Severity::Error,
        why: "can redirect the package registry or expose auth tokens",
    },
    Pattern {
        path: ".yarnrc.yml",
        severity: Severity::Warning,
        why: "can redirect the package registry or enable install-time plugins",
    },
    Pattern {
        path: ".pnpmfile.cjs",
        severity: Severity::Error,
        why: "runs code during dependency resolution",
    },
    Pattern {
        path: "nuget.config",
        severity: Severity::Error,
        why: "can add or redirect NuGet package sources",
    },
    Pattern {
        path: "directory.build.props",
        severity: Severity::Error,
        why: "MSBuild imports it into every project in the tree; it can run commands on build",
    },
    Pattern {
        path: "directory.build.targets",
        severity: Severity::Error,
        why: "MSBuild imports it into every project in the tree; it can run commands on build",
    },
    Pattern {
        path: ".config/dotnet-tools.json",
        severity: Severity::Error,
        why: "local .NET tools are restored and executed with your permissions",
    },
    Pattern {
        path: "global.json",
        severity: Severity::Warning,
        why: "pins the SDK and can pull MSBuild SDKs that run during project evaluation",
    },
    Pattern {
        path: "directory.packages.props",
        severity: Severity::Info,
        why: "central package versions; per-package details come from the nuget-package rule",
    },
    Pattern {
        path: "azure-pipelines.yml",
        severity: Severity::Error,
        why: "CI pipelines run with service connections and secrets",
    },
    Pattern {
        path: "jenkinsfile",
        severity: Severity::Error,
        why: "CI pipelines run with credentials and agent permissions",
    },
    Pattern {
        path: "plumb.toml",
        severity: Severity::Error,
        why: "the gate's own policy: changes here can weaken the checks",
    },
    Pattern {
        path: ".husky/",
        severity: Severity::Warning,
        why: "git hooks run commands on every commit or push",
    },
];

/// Patterns must be lowercase: matching is case-insensitive
/// (NuGet.Config / nuget.config / NuGet.config are all valid).
fn matches(path: &str, pattern: &str) -> bool {
    let path = path.to_ascii_lowercase();
    if pattern.ends_with('/') {
        path.starts_with(pattern) || path.contains(&format!("/{pattern}"))
    } else {
        path == pattern || path.ends_with(&format!("/{pattern}"))
    }
}

pub struct RiskyFiles;

impl Rule for RiskyFiles {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        Ok(changes
            .files
            .iter()
            .filter_map(|file| {
                let p = PATTERNS.iter().find(|p| matches(&file.path, p.path))?;
                Some(Finding::new(
                    "risky-file",
                    "risky-file",
                    p.severity,
                    file.path.clone(),
                    None,
                    Some(p.path.to_string()),
                    format!("file {}: {}", file.status.verb(), p.why),
                ))
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::{ChangedFile, Status};

    fn changes(paths: &[&str]) -> ChangeSet {
        ChangeSet {
            root: Default::default(),
            merge_base: String::new(),
            head: String::new(),
            files: paths
                .iter()
                .map(|p| ChangedFile {
                    status: Status::Modified,
                    path: p.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn flags_workflow_and_agent_config() {
        let f = RiskyFiles
            .check(&changes(&[
                ".github/workflows/ci.yml",
                ".claude/settings.json",
            ]))
            .unwrap();
        assert_eq!(f.len(), 2);
        assert!(f.iter().all(|x| x.severity == Severity::Error));
    }

    #[test]
    fn matches_at_any_depth() {
        let f = RiskyFiles
            .check(&changes(&["packages/web/.claude/settings.json"]))
            .unwrap();
        assert_eq!(f.len(), 1);
    }

    #[test]
    fn ignores_normal_files_and_lookalikes() {
        let f = RiskyFiles
            .check(&changes(&["src/app.ts", "docs/not.npmrc", "my.claude/x"]))
            .unwrap();
        assert!(f.is_empty());
    }

    #[test]
    fn flags_dotnet_files_case_insensitively() {
        let f = RiskyFiles
            .check(&changes(&[
                "src/NuGet.Config",
                "Directory.Build.props",
                ".config/dotnet-tools.json",
                "src/App/Program.cs",
            ]))
            .unwrap();
        assert_eq!(f.len(), 3);
        assert!(f.iter().all(|x| x.severity == Severity::Error));
    }

    #[test]
    fn specific_pattern_wins_over_general() {
        let f = RiskyFiles
            .check(&changes(&[".cursor/mcp.json", ".cursor/rules.md"]))
            .unwrap();
        assert_eq!(f[0].severity, Severity::Error);
        assert_eq!(f[1].severity, Severity::Warning);
    }
}
