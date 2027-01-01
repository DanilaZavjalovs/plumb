use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Ordered so that `Info < Warning < Error`; used for `--fail-on`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// One problem found by a rule. This is the unit of output (JSON, SARIF later).
#[derive(Debug, Clone, Serialize)]
pub struct Finding {
    /// Stable fingerprint of (code, file, subject): the same issue keeps its
    /// id across runs, whatever its line number or wording. `plumb label`
    /// and `plumb stats` use it.
    pub id: String,
    pub rule: &'static str,
    /// Machine-readable kind within a rule, for example `nuget.lookalike-edit`.
    pub code: &'static str,
    pub severity: Severity,
    pub file: String,
    pub line: Option<u32>,
    /// What the finding is about besides the file: a package ID, a policy
    /// glob, a source URL. Never a secret.
    pub subject: Option<String>,
    pub message: String,
    /// Set if the policy of the base branch waives the finding. It is still
    /// reported, but does not fail the run.
    pub waiver: Option<Box<WaivedBy>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WaivedBy {
    pub owner: String,
    pub reason: String,
    /// The last day on which the waiver counts, such as `2027-03-31` (UTC).
    pub until: String,
}

impl Finding {
    pub fn new(
        rule: &'static str,
        code: &'static str,
        severity: Severity,
        file: String,
        line: Option<u32>,
        subject: Option<String>,
        message: String,
    ) -> Self {
        let id = fingerprint(code, &file, subject.as_deref());
        Finding {
            id,
            rule,
            code,
            severity,
            file,
            line,
            subject,
            message,
            waiver: None,
        }
    }
}

/// 12 hex characters of SHA-256 over code, file and subject.
pub fn fingerprint(code: &str, file: &str, subject: Option<&str>) -> String {
    let mut h = Sha256::new();
    h.update(code.as_bytes());
    h.update([0u8]);
    h.update(file.as_bytes());
    h.update([0u8]);
    h.update(subject.unwrap_or("").as_bytes());
    h.finalize()
        .iter()
        .take(6)
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding(file: &str, line: Option<u32>, message: &str) -> Finding {
        Finding::new(
            "nuget-package",
            "nuget.new-package",
            Severity::Warning,
            file.to_string(),
            line,
            Some("Serilog".to_string()),
            message.to_string(),
        )
    }

    #[test]
    fn id_ignores_line_and_wording() {
        let a = finding("src/App.csproj", Some(3), "first wording");
        let b = finding("src/App.csproj", Some(40), "second wording");
        assert_eq!(a.id, b.id);
        assert_eq!(a.id.len(), 12);
        assert!(a.id.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn id_depends_on_code_file_and_subject() {
        let base = fingerprint("c", "f", Some("s"));
        assert_ne!(base, fingerprint("c2", "f", Some("s")));
        assert_ne!(base, fingerprint("c", "f2", Some("s")));
        assert_ne!(base, fingerprint("c", "f", Some("s2")));
        assert_ne!(base, fingerprint("c", "f", None));
        // The separator keeps ("ab", "c") apart from ("a", "bc").
        assert_ne!(fingerprint("ab", "c", None), fingerprint("a", "bc", None));
    }
}
