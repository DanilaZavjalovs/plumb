//! Local data for improving plumb: a log of runs and your verdicts on findings.
//!
//! Both files are JSON Lines under `<git common dir>/plumb/` (see
//! `git::data_dir`). Nothing is ever sent anywhere. Runs are only recorded
//! when asked (`plumb check --record` or `PLUMB_RECORD=1`).

use crate::finding::{Finding, Severity};
use anyhow::{bail, Context, Result};
use clap::ValueEnum;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNS_FILE: &str = "runs.jsonl";
pub const LABELS_FILE: &str = "labels.jsonl";

/// Shortest finding-id prefix `plumb label` accepts.
const MIN_ID_PREFIX: usize = 4;

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A finding as stored in the run log. Never holds a message, so a secret
/// that a message might mention cannot end up in the log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordedFinding {
    pub id: String,
    pub rule: String,
    pub code: String,
    pub severity: Severity,
    pub file: String,
    pub subject: Option<String>,
}

impl From<&Finding> for RecordedFinding {
    fn from(f: &Finding) -> Self {
        RecordedFinding {
            id: f.id.clone(),
            rule: f.rule.to_string(),
            code: f.code.to_string(),
            severity: f.severity,
            file: f.file.clone(),
            subject: f.subject.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub v: u32,
    pub ts: u64,
    pub tool: String,
    pub base: String,
    pub merge_base: String,
    pub head: String,
    pub policy_source: String,
    pub files_changed: usize,
    pub duration_ms: u64,
    pub exit_code: i32,
    pub findings: Vec<RecordedFinding>,
}

/// Your verdict on a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Label {
    /// A real problem worth reporting.
    Useful,
    /// Wrong or irrelevant: a false positive.
    Noise,
    /// Correct, but you accept it (a candidate for policy or a waiver).
    Expected,
}

impl Label {
    pub fn as_str(self) -> &'static str {
        match self {
            Label::Useful => "useful",
            Label::Noise => "noise",
            Label::Expected => "expected",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LabelRecord {
    pub v: u32,
    pub ts: u64,
    pub id: String,
    pub label: Label,
    pub note: Option<String>,
}

/// Appends one JSON line. The line is written with a single call, so
/// concurrent runs do not interleave inside a line.
pub fn append<T: Serialize>(dir: &Path, file: &str, record: &T) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let path = dir.join(file);
    let mut line = serde_json::to_string(record)?;
    line.push('\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("cannot open {}", path.display()))?;
    f.write_all(line.as_bytes())
        .with_context(|| format!("cannot write {}", path.display()))?;
    Ok(())
}

/// Reads every parsable line of a JSON Lines file; also returns how many
/// lines were skipped. A missing file is an empty log, not an error.
pub fn read_all<T: DeserializeOwned>(dir: &Path, file: &str) -> Result<(Vec<T>, usize)> {
    let path = dir.join(file);
    let text = match fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), 0)),
        Err(e) => return Err(e).with_context(|| format!("cannot read {}", path.display())),
    };
    let mut items = Vec::new();
    let mut skipped = 0;
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        match serde_json::from_str::<T>(line) {
            Ok(item) => items.push(item),
            Err(_) => skipped += 1,
        }
    }
    Ok((items, skipped))
}

/// All finding ids that appear in the given runs.
pub fn known_ids(runs: &[RunRecord]) -> BTreeSet<String> {
    runs.iter()
        .flat_map(|r| r.findings.iter().map(|f| f.id.clone()))
        .collect()
}

/// Expands an id or a unique prefix (at least 4 characters, optional `#`).
pub fn resolve_id(known: &BTreeSet<String>, input: &str) -> Result<String> {
    let prefix = input.trim().trim_start_matches('#').to_ascii_lowercase();
    if prefix.len() < MIN_ID_PREFIX {
        bail!("`{input}` is too short: give at least {MIN_ID_PREFIX} characters of the finding id");
    }
    let matches: Vec<&String> = known.iter().filter(|id| id.starts_with(&prefix)).collect();
    match matches.as_slice() {
        [] => bail!("no recorded finding has an id starting with `{prefix}` (record runs with `plumb check --record`)"),
        [one] => Ok((*one).clone()),
        _ => bail!("`{prefix}` matches {} findings: give more characters", matches.len()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(list: &[&str]) -> BTreeSet<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn sample_run(ts: u64) -> RunRecord {
        RunRecord {
            v: 1,
            ts,
            tool: "0.1.0".to_string(),
            base: "main".to_string(),
            merge_base: "abc".to_string(),
            head: "def".to_string(),
            policy_source: "none".to_string(),
            files_changed: 2,
            duration_ms: 15,
            exit_code: 1,
            findings: vec![RecordedFinding {
                id: "a1b2c3d4e5f6".to_string(),
                rule: "risky-file".to_string(),
                code: "risky-file".to_string(),
                severity: Severity::Error,
                file: ".mcp.json".to_string(),
                subject: Some(".mcp.json".to_string()),
            }],
        }
    }

    #[test]
    fn append_and_read_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        append(dir.path(), RUNS_FILE, &sample_run(1)).unwrap();
        append(dir.path(), RUNS_FILE, &sample_run(2)).unwrap();
        let (runs, skipped) = read_all::<RunRecord>(dir.path(), RUNS_FILE).unwrap();
        assert_eq!(skipped, 0);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[1].ts, 2);
        assert_eq!(runs[0].findings[0].severity, Severity::Error);
    }

    #[test]
    fn missing_file_is_an_empty_log_and_bad_lines_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let (runs, skipped) = read_all::<RunRecord>(dir.path(), RUNS_FILE).unwrap();
        assert!(runs.is_empty() && skipped == 0);

        append(dir.path(), RUNS_FILE, &sample_run(1)).unwrap();
        let path = dir.path().join(RUNS_FILE);
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("this is not json\n\n");
        fs::write(&path, text).unwrap();
        let (runs, skipped) = read_all::<RunRecord>(dir.path(), RUNS_FILE).unwrap();
        assert_eq!(runs.len(), 1);
        assert_eq!(skipped, 1);
    }

    #[test]
    fn labels_serialise_in_lowercase() {
        let rec = LabelRecord {
            v: 1,
            ts: 5,
            id: "a1b2c3d4e5f6".to_string(),
            label: Label::Noise,
            note: None,
        };
        let json = serde_json::to_string(&rec).unwrap();
        assert!(json.contains("\"label\":\"noise\""));
        let back: LabelRecord = serde_json::from_str(&json).unwrap();
        assert_eq!(back.label, Label::Noise);
    }

    #[test]
    fn collects_known_ids() {
        let known = known_ids(&[sample_run(1), sample_run(2)]);
        assert_eq!(known.len(), 1);
        assert!(known.contains("a1b2c3d4e5f6"));
    }

    #[test]
    fn resolves_prefixes() {
        let known = ids(&["a1b2c3d4e5f6", "a1b2ffffffff", "0123456789ab"]);
        assert_eq!(resolve_id(&known, "0123").unwrap(), "0123456789ab");
        assert_eq!(resolve_id(&known, "#0123").unwrap(), "0123456789ab");
        assert_eq!(resolve_id(&known, "A1B2C").unwrap(), "a1b2c3d4e5f6");
        assert_eq!(resolve_id(&known, "0123456789ab").unwrap(), "0123456789ab");
    }

    #[test]
    fn rejects_short_unknown_and_ambiguous_ids() {
        let known = ids(&["a1b2c3d4e5f6", "a1b2ffffffff"]);
        assert!(resolve_id(&known, "a1b")
            .unwrap_err()
            .to_string()
            .contains("too short"));
        assert!(resolve_id(&known, "dead")
            .unwrap_err()
            .to_string()
            .contains("no recorded finding"));
        assert!(resolve_id(&known, "a1b2")
            .unwrap_err()
            .to_string()
            .contains("matches 2"));
    }
}
