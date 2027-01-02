//! Rule `risky-file`: changes to files that control the build, CI, packages
//! or the permissions of an agent.
//!
//! If only versions were changed in it, as by a bot, that is the warning
//! `risky-file.version-only`, see [`version_only`].
//!
//! Such a file can also be ignored by git: agents and tools still read it,
//! but no diff and no review shows it. Whether the change created it cannot
//! be proven, a developer may have had it for months, so an ignored file is
//! never an error:
//!
//! | situation                                       | code                       | severity |
//! |-------------------------------------------------|----------------------------|----------|
//! | the ignore rule itself was added by the change  | `risky-file.newly-ignored` | warning  |
//! | any other ignored file                          | `risky-file.ignored`       | info     |

use super::{version_only, Rule};
use crate::finding::{Finding, Severity};
use crate::git::{self, ChangeSet, ChangedFile, IgnoreRule, Status};
use anyhow::Result;
use std::collections::BTreeMap;
use std::path::Path;

const RULE: &str = "risky-file";

struct Pattern {
    /// Trailing `/` means "any file under this directory". Otherwise it is a
    /// file path suffix. Both match at any depth (monorepo friendly).
    path: &'static str,
    severity: Severity,
    why: &'static str,
}

/// First match wins, so keep specific patterns before general ones.
const PATTERNS: &[Pattern] = &[
    // Instruction files change often, so they stay at warning even inside a
    // directory such as `.claude/`.
    Pattern {
        path: "AGENTS.md",
        severity: Severity::Warning,
        why: AGENT_INSTRUCTIONS,
    },
    Pattern {
        path: "CLAUDE.md",
        severity: Severity::Warning,
        why: AGENT_INSTRUCTIONS,
    },
    Pattern {
        path: ".github/copilot-instructions.md",
        severity: Severity::Warning,
        why: AGENT_INSTRUCTIONS,
    },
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
        path: ".codex/",
        severity: Severity::Error,
        why: "agent settings and hooks can grant permissions or run commands on this machine",
    },
    Pattern {
        path: ".gemini/",
        severity: Severity::Error,
        why: "agent settings and hooks can grant permissions or run commands on this machine",
    },
    Pattern {
        path: ".windsurf/hooks.json",
        severity: Severity::Error,
        why: "agent hooks run commands on this machine",
    },
    Pattern {
        path: ".windsurf/",
        severity: Severity::Warning,
        why: "editor/agent rules steer what the agent does",
    },
    Pattern {
        path: ".vscode/tasks.json",
        severity: Severity::Error,
        why: "tasks can run commands automatically when the folder is opened",
    },
    Pattern {
        path: ".vscode/settings.json",
        severity: Severity::Warning,
        why: "workspace settings can change which tools the editor and its agents run",
    },
    Pattern {
        path: ".devcontainer/",
        severity: Severity::Warning,
        why: "dev containers run commands when they are opened, some of them on the host",
    },
    Pattern {
        path: ".github/workflows/",
        severity: Severity::Error,
        why: "CI workflows run with repository secrets and permissions",
    },
    Pattern {
        path: ".github/actions/",
        severity: Severity::Error,
        why: "local actions run inside CI workflows, with their secrets and permissions",
    },
    // GitHub reads it from `.github/`, the root or `docs/`.
    Pattern {
        path: "codeowners",
        severity: Severity::Error,
        why: "decides whose review is required: changes here can remove a reviewer",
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
        path: "directory.build.rsp",
        severity: Severity::Error,
        why: "MSBuild adds its command-line switches to every build in the tree",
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
        path: "azure-pipelines.yaml",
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
    Pattern {
        path: ".githooks/",
        severity: Severity::Warning,
        why: "git hooks run commands on every commit or push",
    },
    Pattern {
        path: ".gitmodules",
        severity: Severity::Warning,
        why: "can point a submodule, and the code it brings, to another repository",
    },
];

const AGENT_INSTRUCTIONS: &str = "instructions here steer what coding agents do in this repository";

/// A lower-case pattern matches in any case (NuGet.Config / nuget.config /
/// NuGet.config are all valid). A pattern with capital letters matches only
/// as written: `AGENTS.md` steers agents, `docs/agents.md` is a page.
fn matches(path: &str, pattern: &str) -> bool {
    let exact = pattern.contains(|c: char| c.is_ascii_uppercase());
    let path = if exact {
        path.to_string()
    } else {
        path.to_ascii_lowercase()
    };
    if pattern.ends_with('/') {
        path.starts_with(pattern) || path.contains(&format!("/{pattern}"))
    } else {
        path == pattern || path.ends_with(&format!("/{pattern}"))
    }
}

fn find_pattern(path: &str) -> Option<&'static Pattern> {
    PATTERNS.iter().find(|p| matches(path, p.path))
}

/// Risky paths behind one entry of [`ChangeSet::ignored`].
///
/// An ignored directory that is risky as a whole (`.claude/`) is one path. In
/// any other directory only the places that a pattern names are looked at:
/// `.vscode/` leads to `.vscode/tasks.json`, `node_modules/` to nothing.
fn risky_ignored(root: &Path, entry: &str) -> Vec<(String, &'static Pattern)> {
    if let Some(p) = find_pattern(entry) {
        return vec![(entry.to_string(), p)];
    }
    if !entry.ends_with('/') {
        return Vec::new();
    }
    let mut found = Vec::new();
    for p in PATTERNS {
        for (slash, _) in p.path.match_indices('/') {
            let path = format!("{entry}{}", &p.path[slash + 1..]);
            if matches(&path, p.path) && root.join(&path).exists() {
                found.push((path, p));
            }
        }
    }
    found
}

/// The base version of every `.gitignore` that `rules` come from, each read
/// once. Only these can prove that a rule is new; personal ignore files have
/// no history.
fn base_ignore_files<'a>(
    changes: &ChangeSet,
    rules: impl Iterator<Item = &'a IgnoreRule>,
) -> Result<BTreeMap<&'a str, String>> {
    let mut texts = BTreeMap::new();
    for rule in rules {
        let source = Path::new(&rule.source);
        let in_repo = !source.has_root() && source.file_name() == Some(".gitignore".as_ref());
        if in_repo && !texts.contains_key(rule.source.as_str()) {
            let text = changes.read_old(&rule.source)?.unwrap_or_default();
            texts.insert(rule.source.as_str(), text);
        }
    }
    Ok(texts)
}

/// Findings for risky files that git ignores.
fn check_ignored(changes: &ChangeSet) -> Result<Vec<Finding>> {
    let found: Vec<(String, &Pattern)> = changes
        .ignored
        .iter()
        .flat_map(|entry| risky_ignored(&changes.root, entry))
        .collect();
    let paths: Vec<&str> = found.iter().map(|(path, _)| path.as_str()).collect();
    let rules = git::ignore_rules(&changes.root, &paths)?;
    let base = base_ignore_files(changes, rules.values())?;

    let mut out = Vec::new();
    for (path, p) in &found {
        let new_rule = rules.get(path).filter(|rule| {
            base.get(rule.source.as_str())
                .is_some_and(|text| !text.lines().any(|l| l.trim_end() == rule.pattern))
        });
        let (code, severity, message) = match new_rule {
            Some(rule) => (
                "risky-file.newly-ignored",
                p.severity.min(Severity::Warning),
                format!(
                    "ignored by git because of a rule this change adds ({}:{} `{}`), so no review will show it: {}",
                    rule.source, rule.line, rule.pattern, p.why
                ),
            ),
            None => (
                "risky-file.ignored",
                Severity::Info,
                format!(
                    "ignored by git, so plumb cannot tell whether this change touched it: {}",
                    p.why
                ),
            ),
        };
        out.push(Finding::new(
            RULE,
            code,
            severity,
            path.clone(),
            None,
            Some(p.path.to_string()),
            message,
        ));
    }
    Ok(out)
}

/// The versions, if nothing else was changed in the file. If plumb cannot read
/// it or is not sure, the file counts as any other risky file, so nothing is
/// lost.
fn only_versions(changes: &ChangeSet, file: &ChangedFile, p: &Pattern) -> Option<String> {
    let path = &file.path;
    // With a filter git can have another file than the one on disk.
    if file.status != Status::Modified || file.repository || changes.filtered.contains_key(path) {
        return None;
    }
    let old = changes.read_old(path).ok()??;
    let on_disk = changes.root.join(path).symlink_metadata();
    if on_disk.is_ok_and(|m| !m.is_file()) {
        return None;
    }
    let new = changes.read_new(path).ok()??;
    version_only::describe(p.path, path, &old, &new)
}

pub struct RiskyFiles;

impl Rule for RiskyFiles {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out: Vec<Finding> = changes
            .files
            .iter()
            .filter_map(|file| {
                // A submodule at `.claude` is what the pattern `.claude/` means.
                let (path, p) = [Some(file.path.clone()), file.folder()]
                    .into_iter()
                    .flatten()
                    .find_map(|path| find_pattern(&path).map(|p| (path, p)))?;
                let (code, severity, message) = match only_versions(changes, file, p) {
                    Some(versions) => (
                        "risky-file.version-only",
                        Severity::Warning,
                        format!("file modified, but only versions were changed: {versions}"),
                    ),
                    None => (
                        "risky-file",
                        p.severity,
                        format!("file {}: {}", file.status.verb(), p.why),
                    ),
                };
                let subject = Some(p.path.to_string());
                Some(Finding::new(
                    RULE, code, severity, path, None, subject, message,
                ))
            })
            .collect();
        out.extend(check_ignored(changes)?);
        Ok(out)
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
                    repository: false,
                })
                .collect(),
            ..Default::default()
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
    fn looks_into_ignored_directories_only_where_a_pattern_points() {
        let dir = tempfile::tempdir().unwrap();
        for f in [
            "web/.vscode/tasks.json",
            ".config/foo/dotnet-tools.json",
            ".github/workflows/ci.yml",
            "node_modules/p/.npmrc",
        ] {
            let path = dir.path().join(f);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        let found = |entry: &str| -> Vec<String> {
            let hits = risky_ignored(dir.path(), entry);
            hits.into_iter().map(|(path, _)| path).collect()
        };
        assert_eq!(found("web/.vscode/"), ["web/.vscode/tasks.json"]);
        assert_eq!(found(".github/"), [".github/workflows/"]);
        assert_eq!(found(".claude/"), [".claude/"]);
        assert_eq!(found(".mcp.json"), [".mcp.json"]);
        for silent in [".config/", ".config/foo/", "node_modules/", "a.log"] {
            assert!(found(silent).is_empty(), "{silent}");
        }
    }

    #[test]
    fn covers_agents_ci_editors_and_git() {
        use Severity::{Error, Warning};
        let expected = [
            // Instructions change often: never more than a warning, wherever
            // they are.
            ("AGENTS.md", Warning),
            ("src/api/AGENTS.md", Warning),
            ("CLAUDE.md", Warning),
            (".claude/CLAUDE.md", Warning),
            (".github/copilot-instructions.md", Warning),
            (".codex/config.toml", Error),
            (".gemini/settings.json", Error),
            (".windsurf/hooks.json", Error),
            (".windsurf/rules/style.md", Warning),
            (".github/actions/build/action.yml", Error),
            (".github/CODEOWNERS", Error),
            ("CODEOWNERS", Error),
            ("azure-pipelines.yaml", Error),
            ("Directory.Build.rsp", Error),
            (".githooks/pre-commit", Warning),
            (".vscode/settings.json", Warning),
            (".devcontainer/devcontainer.json", Warning),
            (".gitmodules", Warning),
        ];
        for (path, severity) in expected {
            let f = RiskyFiles.check(&changes(&[path])).unwrap();
            assert_eq!(f.len(), 1, "{path}");
            assert_eq!(f[0].severity, severity, "{path}");
        }
        for path in [
            // A page about agents is not an instruction file.
            "docs/agents.md",
            "docs/claude.md",
            "docs/MY-AGENTS.md",
            ".vscode/launch.json",
            ".github/ISSUE_TEMPLATE/bug.md",
            "src/actions/index.ts",
        ] {
            let f = RiskyFiles.check(&changes(&[path])).unwrap();
            assert!(f.is_empty(), "{path}");
        }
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
