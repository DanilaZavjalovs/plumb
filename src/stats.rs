//! `plumb stats`: summarises the run log and your labels.
//!
//! Privacy: with `names = false` the result holds only counts per finding
//! code, run timings and dates. No file paths, package names, source URLs,
//! policy globs or finding ids, so the JSON can be pasted into a chat or a
//! ticket as it is. `names = true` adds the most frequent unlabeled and
//! noisy findings with their file and subject.

use crate::finding::Severity;
use crate::record::{Label, LabelRecord, RunRecord};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};

/// How many findings the name lists hold.
const TOP: usize = 10;

#[derive(Debug, Serialize)]
pub struct Spread {
    pub median: u64,
    pub max: u64,
}

#[derive(Debug, Serialize)]
pub struct CodeStats {
    pub rule: String,
    pub code: String,
    pub severity: Severity,
    /// Distinct findings (by id) with this code.
    pub findings: usize,
    /// In how many runs they appeared, summed over the findings.
    pub occurrences: usize,
    pub useful: usize,
    pub noise: usize,
    pub expected: usize,
    pub unlabeled: usize,
    /// `noise / (useful + noise + expected)`; `None` until something is labeled.
    pub noise_rate: Option<f64>,
}

#[derive(Debug, Serialize)]
pub struct NamedFinding {
    pub id: String,
    pub code: String,
    pub severity: Severity,
    pub file: String,
    pub subject: Option<String>,
    pub occurrences: usize,
    pub label: Option<Label>,
}

#[derive(Debug, Serialize)]
pub struct Stats {
    pub version: u32,
    pub runs: usize,
    pub first_run: Option<String>,
    pub last_run: Option<String>,
    /// Log lines that could not be read and were ignored.
    pub skipped_lines: usize,
    pub exit_codes: BTreeMap<String, usize>,
    pub policy_sources: BTreeMap<String, usize>,
    pub duration_ms: Spread,
    pub files_changed: Spread,
    pub by_code: Vec<CodeStats>,
    /// Only with `names = true`: most frequent findings without a label.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unlabeled: Option<Vec<NamedFinding>>,
    /// Only with `names = true`: most frequent findings labeled `noise`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub noise: Option<Vec<NamedFinding>>,
}

struct Agg {
    rule: String,
    code: String,
    severity: Severity,
    file: String,
    subject: Option<String>,
    occurrences: usize,
}

fn spread(mut values: Vec<u64>) -> Spread {
    if values.is_empty() {
        return Spread { median: 0, max: 0 };
    }
    values.sort_unstable();
    Spread {
        median: values[(values.len() - 1) / 2],
        max: values[values.len() - 1],
    }
}

fn round2(x: f64) -> f64 {
    (x * 100.0).round() / 100.0
}

/// `YYYY-MM-DD` (UTC) for a Unix timestamp. Days-to-civil conversion after
/// Howard Hinnant's `civil_from_days`.
pub fn format_date(ts: u64) -> String {
    let z = (ts / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

fn named(id: &str, a: &Agg, label: Option<Label>) -> NamedFinding {
    NamedFinding {
        id: id.to_string(),
        code: a.code.clone(),
        severity: a.severity,
        file: a.file.clone(),
        subject: a.subject.clone(),
        occurrences: a.occurrences,
        label,
    }
}

pub fn compute(
    runs: &[RunRecord],
    labels: &[LabelRecord],
    skipped_lines: usize,
    names: bool,
) -> Stats {
    // Later labels win, so a finding can be re-labeled.
    let mut label_of: HashMap<&str, Label> = HashMap::new();
    for l in labels {
        label_of.insert(l.id.as_str(), l.label);
    }

    // Distinct findings, counted once per run.
    let mut agg: BTreeMap<String, Agg> = BTreeMap::new();
    for run in runs {
        let mut seen: HashSet<&str> = HashSet::new();
        for f in &run.findings {
            if !seen.insert(f.id.as_str()) {
                continue;
            }
            let a = agg.entry(f.id.clone()).or_insert_with(|| Agg {
                rule: f.rule.clone(),
                code: f.code.clone(),
                severity: f.severity,
                file: f.file.clone(),
                subject: f.subject.clone(),
                occurrences: 0,
            });
            a.occurrences += 1;
            a.severity = f.severity;
        }
    }

    let mut grouped: BTreeMap<(String, String, Severity), CodeStats> = BTreeMap::new();
    for (id, a) in &agg {
        let entry = grouped
            .entry((a.rule.clone(), a.code.clone(), a.severity))
            .or_insert_with(|| CodeStats {
                rule: a.rule.clone(),
                code: a.code.clone(),
                severity: a.severity,
                findings: 0,
                occurrences: 0,
                useful: 0,
                noise: 0,
                expected: 0,
                unlabeled: 0,
                noise_rate: None,
            });
        entry.findings += 1;
        entry.occurrences += a.occurrences;
        match label_of.get(id.as_str()) {
            Some(Label::Useful) => entry.useful += 1,
            Some(Label::Noise) => entry.noise += 1,
            Some(Label::Expected) => entry.expected += 1,
            None => entry.unlabeled += 1,
        }
    }
    let mut by_code: Vec<CodeStats> = grouped.into_values().collect();
    for c in &mut by_code {
        let labeled = c.useful + c.noise + c.expected;
        c.noise_rate = if labeled == 0 {
            None
        } else {
            Some(round2(c.noise as f64 / labeled as f64))
        };
    }
    by_code.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| a.code.cmp(&b.code))
            .then_with(|| b.severity.cmp(&a.severity))
    });

    let mut exit_codes: BTreeMap<String, usize> = BTreeMap::new();
    let mut policy_sources: BTreeMap<String, usize> = BTreeMap::new();
    for r in runs {
        *exit_codes.entry(r.exit_code.to_string()).or_insert(0) += 1;
        *policy_sources.entry(r.policy_source.clone()).or_insert(0) += 1;
    }

    let top = |wanted: Option<Label>| -> Vec<NamedFinding> {
        let mut v: Vec<NamedFinding> = agg
            .iter()
            .filter(|(id, _)| label_of.get(id.as_str()).copied() == wanted)
            .map(|(id, a)| named(id, a, wanted))
            .collect();
        v.sort_by(|a, b| {
            b.occurrences
                .cmp(&a.occurrences)
                .then_with(|| a.id.cmp(&b.id))
        });
        v.truncate(TOP);
        v
    };

    Stats {
        version: 1,
        runs: runs.len(),
        first_run: runs.iter().map(|r| r.ts).min().map(format_date),
        last_run: runs.iter().map(|r| r.ts).max().map(format_date),
        skipped_lines,
        exit_codes,
        policy_sources,
        duration_ms: spread(runs.iter().map(|r| r.duration_ms).collect()),
        files_changed: spread(runs.iter().map(|r| r.files_changed as u64).collect()),
        by_code,
        unlabeled: if names { Some(top(None)) } else { None },
        noise: if names {
            Some(top(Some(Label::Noise)))
        } else {
            None
        },
    }
}

fn counts(map: &BTreeMap<String, usize>) -> String {
    if map.is_empty() {
        return "-".to_string();
    }
    map.iter()
        .map(|(k, v)| format!("{k} x{v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn render_human(s: &Stats) -> String {
    let mut out = String::new();
    let range = match (&s.first_run, &s.last_run) {
        (Some(a), Some(b)) if a != b => format!(", {a} .. {b}"),
        (Some(a), _) => format!(", {a}"),
        _ => String::new(),
    };
    out.push_str(&format!("plumb stats: {} run(s){range}\n", s.runs));
    out.push_str(&format!("exit codes: {}\n", counts(&s.exit_codes)));
    out.push_str(&format!("policy source: {}\n", counts(&s.policy_sources)));
    out.push_str(&format!(
        "duration (ms): median {}, max {}\n",
        s.duration_ms.median, s.duration_ms.max
    ));
    out.push_str(&format!(
        "files changed: median {}, max {}\n",
        s.files_changed.median, s.files_changed.max
    ));
    if s.skipped_lines > 0 {
        out.push_str(&format!(
            "({} unreadable log line(s) were skipped)\n",
            s.skipped_lines
        ));
    }

    out.push_str("\nFindings by code\n");
    out.push_str(&format!(
        "  {:<30} {:<8} {:>5} {:>5} {:>6} {:>5} {:>8} {:>9} {:>6}\n",
        "CODE", "SEV", "FOUND", "RUNS", "USEFUL", "NOISE", "EXPECTED", "UNLABELED", "NOISE%"
    ));
    for c in &s.by_code {
        let rate = match c.noise_rate {
            Some(r) => format!("{:.0}%", r * 100.0),
            None => "-".to_string(),
        };
        out.push_str(&format!(
            "  {:<30} {:<8} {:>5} {:>5} {:>6} {:>5} {:>8} {:>9} {:>6}\n",
            c.code,
            c.severity.as_str(),
            c.findings,
            c.occurrences,
            c.useful,
            c.noise,
            c.expected,
            c.unlabeled,
            rate
        ));
    }

    let list = |title: &str, items: &Option<Vec<NamedFinding>>, out: &mut String| {
        let Some(items) = items else {
            return;
        };
        if items.is_empty() {
            return;
        }
        out.push_str(&format!("\n{title}\n"));
        for f in items {
            let subject = f.subject.as_deref().unwrap_or("-");
            let short = f.id.len().min(8);
            out.push_str(&format!(
                "  #{}  {}  {}  {}  {}  (x{} run(s))\n",
                &f.id[..short],
                f.code,
                f.severity.as_str(),
                f.file,
                subject,
                f.occurrences
            ));
        }
    };
    list(
        "Unlabeled findings (label with: plumb label <id> --as useful|noise|expected)",
        &s.unlabeled,
        &mut out,
    );
    list("Findings labeled noise", &s.noise, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::record::RecordedFinding;

    fn finding(
        id: &str,
        code: &str,
        severity: Severity,
        file: &str,
        subject: &str,
    ) -> RecordedFinding {
        RecordedFinding {
            id: id.to_string(),
            rule: code.split('.').next().unwrap_or(code).to_string(),
            code: code.to_string(),
            severity,
            file: file.to_string(),
            subject: Some(subject.to_string()),
        }
    }

    fn run(
        ts: u64,
        exit: i32,
        ms: u64,
        files: usize,
        policy: &str,
        f: Vec<RecordedFinding>,
    ) -> RunRecord {
        RunRecord {
            v: 1,
            ts,
            tool: "0.1.0".to_string(),
            base: "main".to_string(),
            merge_base: "abc".to_string(),
            head: "def".to_string(),
            policy_source: policy.to_string(),
            files_changed: files,
            duration_ms: ms,
            exit_code: exit,
            findings: f,
        }
    }

    fn label(id: &str, label: Label) -> LabelRecord {
        LabelRecord {
            v: 1,
            ts: 1,
            id: id.to_string(),
            label,
            note: None,
        }
    }

    const A: &str = "aaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbb";

    fn a() -> RecordedFinding {
        finding(
            A,
            "nuget.lookalike-edit",
            Severity::Warning,
            "src/App/App.csproj",
            "AWSSDK.SES ~ AWSSDK.SQS",
        )
    }

    fn b() -> RecordedFinding {
        finding(
            B,
            "risky-file",
            Severity::Error,
            ".github/workflows/ci.yml",
            ".github/workflows/",
        )
    }

    fn sample_runs() -> Vec<RunRecord> {
        vec![
            run(1_796_515_200, 1, 100, 2, "base", vec![a(), b()]),
            run(1_796_601_600, 0, 300, 5, "none", vec![a()]),
            run(1_796_688_000, 1, 200, 3, "base", vec![a(), b()]),
        ]
    }

    #[test]
    fn formats_dates() {
        assert_eq!(format_date(0), "1970-01-01");
        assert_eq!(format_date(951_782_400), "2000-02-29");
        assert_eq!(format_date(1_700_000_000), "2023-11-14");
        assert_eq!(format_date(1_796_515_200), "2026-12-06");
    }

    #[test]
    fn computes_run_level_numbers() {
        let s = compute(&sample_runs(), &[], 0, false);
        assert_eq!(s.runs, 3);
        assert_eq!(s.first_run.as_deref(), Some("2026-12-06"));
        assert_eq!(s.last_run.as_deref(), Some("2026-12-08"));
        assert_eq!(s.exit_codes.get("0"), Some(&1));
        assert_eq!(s.exit_codes.get("1"), Some(&2));
        assert_eq!(s.policy_sources.get("base"), Some(&2));
        assert_eq!(s.duration_ms.median, 200);
        assert_eq!(s.duration_ms.max, 300);
        assert_eq!(s.files_changed.median, 3);
        assert_eq!(s.files_changed.max, 5);
    }

    #[test]
    fn groups_by_code_most_frequent_first() {
        let s = compute(&sample_runs(), &[], 0, false);
        assert_eq!(s.by_code.len(), 2);
        assert_eq!(s.by_code[0].code, "nuget.lookalike-edit");
        assert_eq!(s.by_code[0].findings, 1);
        assert_eq!(s.by_code[0].occurrences, 3);
        assert_eq!(s.by_code[0].unlabeled, 1);
        assert_eq!(s.by_code[0].noise_rate, None);
        assert_eq!(s.by_code[1].code, "risky-file");
        assert_eq!(s.by_code[1].occurrences, 2);
    }

    #[test]
    fn labels_drive_the_noise_rate_and_the_last_label_wins() {
        let labels = [
            label(A, Label::Useful),
            label(A, Label::Noise),
            label(B, Label::Expected),
        ];
        let s = compute(&sample_runs(), &labels, 0, false);
        assert_eq!(s.by_code[0].noise, 1);
        assert_eq!(s.by_code[0].useful, 0);
        assert_eq!(s.by_code[0].noise_rate, Some(1.0));
        assert_eq!(s.by_code[1].expected, 1);
        assert_eq!(s.by_code[1].noise_rate, Some(0.0));
    }

    #[test]
    fn a_finding_is_counted_once_per_run() {
        let runs = vec![run(1, 1, 1, 1, "none", vec![a(), a()])];
        let s = compute(&runs, &[], 0, false);
        assert_eq!(s.by_code[0].findings, 1);
        assert_eq!(s.by_code[0].occurrences, 1);
    }

    #[test]
    fn json_without_names_holds_no_names() {
        let labels = [label(A, Label::Noise)];
        let s = compute(&sample_runs(), &labels, 0, false);
        let json = serde_json::to_string(&s).unwrap();
        for secret in [
            "App.csproj",
            "AWSSDK",
            "workflows",
            A,
            B,
            "unlabeled\":[",
            "\"noise\":[",
        ] {
            assert!(!json.contains(secret), "{secret} leaked into: {json}");
        }
        assert!(json.contains("nuget.lookalike-edit"));
    }

    #[test]
    fn names_mode_lists_unlabeled_and_noisy_findings() {
        let labels = [label(A, Label::Noise)];
        let s = compute(&sample_runs(), &labels, 0, true);
        let unlabeled = s.unlabeled.as_ref().unwrap();
        assert_eq!(unlabeled.len(), 1);
        assert_eq!(unlabeled[0].id, B);
        assert_eq!(unlabeled[0].occurrences, 2);
        let noise = s.noise.as_ref().unwrap();
        assert_eq!(noise[0].id, A);
        assert_eq!(noise[0].label, Some(Label::Noise));
        assert_eq!(noise[0].subject.as_deref(), Some("AWSSDK.SES ~ AWSSDK.SQS"));
    }

    #[test]
    fn empty_input_is_fine() {
        let s = compute(&[], &[], 2, true);
        assert_eq!(s.runs, 0);
        assert_eq!(s.first_run, None);
        assert!(s.by_code.is_empty());
        assert_eq!(s.duration_ms.max, 0);
        let text = render_human(&s);
        assert!(text.contains("0 run(s)"));
        assert!(text.contains("2 unreadable"));
    }

    #[test]
    fn human_output_shows_columns_and_label_hint() {
        let labels = [label(A, Label::Noise)];
        let text = render_human(&compute(&sample_runs(), &labels, 0, true));
        assert!(text.contains("3 run(s), 2026-12-06 .. 2026-12-08"));
        assert!(text.contains("nuget.lookalike-edit"));
        assert!(text.contains("100%"));
        assert!(text.contains("plumb label <id> --as useful|noise|expected"));
        assert!(text.contains("#bbbbbbbb"));
        assert!(text.contains("Findings labeled noise"));
    }
}
