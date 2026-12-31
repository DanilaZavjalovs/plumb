//! Rule `nested-repo`: folders that are git repositories of their own.
//!
//! git lists such a folder as one entry and says nothing about the files in
//! it. No other rule can look at them, so this one says that they were not
//! checked: a clone or worktree inside the repository, a submodule, or a
//! folder that became one through `git add`.

use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::ChangeSet;
use anyhow::Result;

const RULE: &str = "nested-repo";

pub struct NestedRepos;

impl Rule for NestedRepos {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let report = |code: &'static str, severity: Severity, path: String, message: String| {
            Finding::new(RULE, code, severity, path, None, None, message)
        };
        let changed = changes.files.iter().filter_map(|file| {
            let folder = file.folder()?;
                let message = format!(
                    "folder {}: it is a git repository of its own, so plumb did not check what is in it",
                    file.status.verb()
                );
            Some(report("nested-repo", Severity::Warning, folder, message))
        });
        // As for ignored risky files: it may have been there for months.
        let ignored = changes
            .ignored
            .iter()
            .filter(|path| path.ends_with('/') && changes.root.join(path).join(".git").exists())
            .map(|path| {
                let message = "ignored by git, and a git repository of its own: plumb did not check what is in it";
                report("nested-repo.ignored", Severity::Info, path.clone(), message.to_string())
            });
        Ok(changed.chain(ignored).collect())
    }
}
