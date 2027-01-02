use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::{ChangeSet, Status};
use crate::policy::{self, Mistake, POLICY_FILE};
use crate::waiver::{one_line, Target, Waiver};
use anyhow::Result;
use toml::Spanned;

/// Shows what a change does to the policy itself: waivers that it adds, and a
/// plumb.toml that will not work once it is in the base branch.
pub struct PolicyChange {
    /// The policy of this run was named on the command line.
    explicit: bool,
}

impl PolicyChange {
    pub fn new(source: &str) -> Self {
        let explicit = source == policy::EXPLICIT;
        Self { explicit }
    }

    fn finding(
        code: &'static str,
        severity: Severity,
        line: Option<u32>,
        subject: Option<String>,
        message: String,
    ) -> Finding {
        let file = POLICY_FILE.to_string();
        Finding::new(
            "policy-change",
            code,
            severity,
            file,
            line,
            subject,
            message,
        )
    }

    fn invalid(mistake: Mistake) -> Finding {
        let message = format!(
            "plumb cannot use this file: {}. Once it is in the base branch, every check ends with exit code 2",
            mistake.message
        );
        Self::finding(
            "policy.invalid",
            Severity::Error,
            mistake.line,
            None,
            message,
        )
    }

    fn added(&self, waiver: &Waiver, line: u32, known: bool) -> Result<Finding> {
        let (subject, target) = match waiver.target()? {
            Target::Id(id) => (id.clone(), format!("finding #{id}")),
            Target::Rule { rule, path } => {
                (format!("{rule} {path}"), format!("`{rule}` in `{path}`"))
            }
        };
        let mut message = format!(
            "this change {} for {target} until {} (owner: {}): {}",
            if known {
                "changes the waiver"
            } else {
                "adds a waiver"
            },
            waiver.until,
            one_line(&waiver.owner),
            one_line(&waiver.reason),
        );
        if !self.explicit {
            message.push_str(". It has no effect until it is in the base branch");
        }
        let (code, severity) = ("waiver.added", Severity::Warning);
        Ok(Self::finding(
            code,
            severity,
            Some(line),
            Some(subject),
            message,
        ))
    }
}

impl Rule for PolicyChange {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let changed = changes
            .files
            .iter()
            .any(|f| f.path == POLICY_FILE && f.status != Status::Deleted);
        let Some(text) = changed
            .then(|| changes.read_new(POLICY_FILE))
            .transpose()?
            .flatten()
        else {
            return Ok(Vec::new());
        };
        let new = match policy::examine(&text) {
            Ok(policy) => policy,
            Err(mistake) => return Ok(vec![Self::invalid(mistake)]),
        };
        // If the old one does not work either, all waivers count as new.
        let old = changes.read_old(POLICY_FILE)?.unwrap_or_default();
        let old = policy::examine(&old).map(|p| p.waiver).unwrap_or_default();
        let old: Vec<&Waiver> = old.iter().map(Spanned::get_ref).collect();
        let mut out = Vec::new();
        for entry in &new.waiver {
            let waiver = entry.get_ref();
            if !old.contains(&waiver) {
                let target = waiver.target()?;
                let known = old.iter().any(|o| o.target().is_ok_and(|t| t == target));
                let line = policy::line_at(&text, entry.span().start);
                out.push(self.added(waiver, line, known)?);
            }
        }
        Ok(out)
    }
}
