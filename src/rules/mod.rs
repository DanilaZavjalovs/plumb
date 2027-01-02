mod lookalike;
mod migration_edited;
mod nested_repo;
mod nuget;
mod nuget_source;
mod policy_change;
mod protected_paths;
mod risky_files;
mod version_only;
mod weakened_test;

use crate::finding::Finding;
use crate::git::ChangeSet;
use crate::policy::{LoadedPolicy, Policy};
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

/// Every rule with all its codes. A waiver can name any of them.
const CODES: &[(&str, &[&str])] = &[
    (
        "risky-file",
        &[
            "risky-file",
            "risky-file.ignored",
            "risky-file.newly-ignored",
            "risky-file.version-only",
        ],
    ),
    ("protected-path", &["protected-path"]),
    (
        "nuget-package",
        &[
            "nuget.blocked",
            "nuget.changed",
            "nuget.downgrade",
            "nuget.floating",
            "nuget.lookalike-confusable",
            "nuget.lookalike-edit",
            "nuget.lookalike-separators",
            "nuget.new-allowed",
            "nuget.new-known",
            "nuget.new-package",
            "nuget.non-ascii",
            "nuget.parse-error",
            "nuget.unresolved-name",
            "nuget.upgrade",
        ],
    ),
    (
        "nuget-source",
        &[
            "source.cleartext-credentials",
            "source.insecure",
            "source.local",
            "source.new",
            "source.new-allowed",
            "source.not-allowed",
            "source.parse-error",
        ],
    ),
    ("nested-repo", &["nested-repo", "nested-repo.ignored"]),
    (
        "migration-edited",
        &[
            "migration-edited",
            "migration-edited.deleted",
            "migration-edited.deleted-many",
            "migration-edited.designer",
            "migration-edited.id",
            "migration-edited.renamed",
            "migration-edited.usings-comments",
            "migration-edited.whitespace",
        ],
    ),
    (
        "weakened-test",
        &[
            "weakened-test.always-true",
            "weakened-test.fewer-assertions",
            "weakened-test.no-assertions",
            "weakened-test.removed",
            "weakened-test.skipped",
            "weakened-test.skipped-conditionally",
            "weakened-test.unparsed",
        ],
    ),
    ("policy-change", &["policy.invalid", "waiver.added"]),
];

/// Whether this is the name of a rule or of one of its codes.
pub fn is_known(name: &str) -> bool {
    CODES
        .iter()
        .any(|(rule, codes)| *rule == name || codes.contains(&name))
}

/// The rules with their settings; an error if a setting is wrong.
pub fn all(policy: &Policy, source: &str) -> Result<Vec<Box<dyn Rule>>> {
    let rules: Vec<Box<dyn Rule>> = vec![
        Box::new(risky_files::RiskyFiles),
        Box::new(protected_paths::ProtectedPaths::new(policy)?),
        Box::new(nuget::NugetPackages::new(&policy.nuget)),
        Box::new(nuget_source::NugetSources::new(&policy.nuget)),
        Box::new(nested_repo::NestedRepos),
        Box::new(migration_edited::MigrationEdited::new(&policy.migrations)?),
        Box::new(weakened_test::WeakenedTests),
        Box::new(policy_change::PolicyChange::new(source)),
    ];
    Ok(rules)
}

/// Runs every rule; most severe findings first, then by file and line.
/// The sort is stable and rules run in a fixed order, so output is deterministic.
pub fn run_all(changes: &ChangeSet, loaded: &LoadedPolicy) -> Result<Vec<Finding>> {
    let mut findings = Vec::new();
    for rule in all(&loaded.policy, loaded.source)? {
        findings.extend(rule.check(changes)?);
    }
    for f in &mut findings {
        debug_assert!(
            CODES
                .iter()
                .any(|(rule, codes)| *rule == f.rule && codes.contains(&f.code)),
            "{} / {} is not in CODES",
            f.rule,
            f.code
        );
        // `hidden` has the path of a nested repository without the `/`.
        if let Some(flag) = changes.hidden.get(f.file.trim_end_matches('/')) {
            f.message.push_str(&format!(
                " (`git status` does not show this change: the file is marked {flag})"
            ));
        }
        if let Some(name) = changes.filtered.get(&f.file) {
            f.message.push_str(&format!(
                " (plumb does not run the git filter `{}` of this file, so the difference can come from it)",
                name.escape_debug()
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
