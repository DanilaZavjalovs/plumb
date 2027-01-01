mod lookalike;
mod migration_edited;
mod nested_repo;
mod nuget;
mod nuget_source;
mod protected_paths;
mod risky_files;
mod weakened_test;

use crate::finding::Finding;
use crate::git::ChangeSet;
use crate::policy::Policy;
use anyhow::Result;

/// A deterministic check over a set of changes.
/// Add new rules here: domain invariants...
///
/// A rule returns `Err` only when it could not do its job (for example git
/// failed); that stops the run with exit code 2 instead of reporting a
/// misleading "clean" result.
pub trait Rule {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>>;
}

fn all(policy: &Policy) -> Result<Vec<Box<dyn Rule>>> {
    let rules: Vec<Box<dyn Rule>> = vec![
        Box::new(risky_files::RiskyFiles),
        Box::new(protected_paths::ProtectedPaths::new(policy)?),
        Box::new(nuget::NugetPackages::new(&policy.nuget)),
        Box::new(nuget_source::NugetSources::new(&policy.nuget)),
        Box::new(nested_repo::NestedRepos),
        Box::new(migration_edited::MigrationEdited::new(&policy.migrations)?),
        Box::new(weakened_test::WeakenedTests),
    ];
    Ok(rules)
}

/// Runs every rule; most severe findings first, then by file and line.
/// The sort is stable and rules run in a fixed order, so output is deterministic.
pub fn run_all(changes: &ChangeSet, policy: &Policy) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for rule in all(policy)? {
        findings.extend(rule.check(changes)?);
    }
    for f in &mut findings {
        // `hidden` has the path of a nested repository without the `/`.
        if let Some(flag) = changes.hidden.get(f.file.trim_end_matches('/')) {
            f.message.push_str(&format!(
                " (`git status` does not show this change: the file is marked {flag})"
            ));
        }
    }
    findings.sort_by(|a, b| {
        b.severity
            .cmp(&a.severity)
            .then_with(|| a.file.cmp(&b.file))
            .then_with(|| a.line.cmp(&b.line))
    });
    Ok(findings)
}
