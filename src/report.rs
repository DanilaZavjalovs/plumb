use crate::finding::{Finding, Severity};
use anyhow::Result;
use serde::Serialize;
use std::time::{SystemTime, UNIX_EPOCH};

/// Context recorded in the evidence report so a run can be traced later.
pub struct Meta<'a> {
    pub base: &'a str,
    pub merge_base: &'a str,
    pub head: &'a str,
    pub policy_source: &'a str,
    pub policy_sha256: Option<&'a str>,
}

#[derive(Serialize)]
struct Summary {
    errors: usize,
    warnings: usize,
    info: usize,
}

#[derive(Serialize)]
struct Tool {
    name: &'static str,
    version: &'static str,
}

#[derive(Serialize)]
struct GitInfo<'a> {
    base: &'a str,
    merge_base: &'a str,
    head: &'a str,
}

#[derive(Serialize)]
struct PolicyInfo<'a> {
    source: &'a str,
    sha256: Option<&'a str>,
}

#[derive(Serialize)]
struct JsonReport<'a> {
    version: u32,
    tool: Tool,
    generated_at_unix: u64,
    git: GitInfo<'a>,
    policy: PolicyInfo<'a>,
    summary: Summary,
    findings: &'a [Finding],
}

fn summarize(findings: &[Finding]) -> Summary {
    let count = |s: Severity| findings.iter().filter(|f| f.severity == s).count();
    Summary {
        errors: count(Severity::Error),
        warnings: count(Severity::Warning),
        info: count(Severity::Info),
    }
}

pub fn print_human(findings: &[Finding]) {
    if findings.is_empty() {
        println!("plumb: no findings");
        return;
    }
    for f in findings {
        let loc = match f.line {
            Some(l) => format!("{}:{}", f.file, l),
            None => f.file.clone(),
        };
        println!(
            "{}[{}] {}  #{}\n    {}",
            f.severity.as_str(),
            f.rule,
            loc,
            &f.id[..8],
            f.message
        );
    }
    let s = summarize(findings);
    println!(
        "\n{} error(s), {} warning(s), {} info",
        s.errors, s.warnings, s.info
    );
}

/// The machine-readable report, also used as audit evidence (`--evidence`).
pub fn render_json(findings: &[Finding], meta: &Meta) -> Result<String> {
    let report = JsonReport {
        version: 1,
        tool: Tool {
            name: "plumb",
            version: env!("CARGO_PKG_VERSION"),
        },
        generated_at_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
        git: GitInfo {
            base: meta.base,
            merge_base: meta.merge_base,
            head: meta.head,
        },
        policy: PolicyInfo {
            source: meta.policy_source,
            sha256: meta.policy_sha256,
        },
        summary: summarize(findings),
        findings,
    };
    Ok(serde_json::to_string_pretty(&report)?)
}
