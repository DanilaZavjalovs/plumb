use crate::finding::{Finding, Severity};
use crate::prove;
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
pub struct Summary {
    pub errors: usize,
    pub warnings: usize,
    pub info: usize,
    /// Not part of the other numbers.
    pub waived: usize,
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

/// What every report starts with.
#[derive(Serialize)]
struct Header<'a> {
    version: u32,
    tool: Tool,
    generated_at_unix: u64,
    git: GitInfo<'a>,
    policy: PolicyInfo<'a>,
}

impl<'a> Header<'a> {
    fn new(meta: &Meta<'a>) -> Self {
        Header {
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
        }
    }
}

#[derive(Serialize)]
struct JsonReport<'a> {
    #[serde(flatten)]
    header: Header<'a>,
    summary: Summary,
    findings: &'a [Finding],
}

#[derive(Serialize)]
struct ProveReport<'a> {
    #[serde(flatten)]
    header: Header<'a>,
    #[serde(flatten)]
    result: &'a prove::Report,
}

/// The report of `plumb prove`. It has no output of the test run and no
/// command line: either could hold a secret.
pub fn render_prove_json(result: &prove::Report, meta: &Meta) -> Result<String> {
    let header = Header::new(meta);
    Ok(serde_json::to_string_pretty(&ProveReport {
        header,
        result,
    })?)
}

pub fn summarize(findings: &[Finding]) -> Summary {
    let count = |s: Severity| {
        let counts = findings.iter().filter(|f| f.waiver.is_none());
        counts.filter(|f| f.severity == s).count()
    };
    Summary {
        errors: count(Severity::Error),
        warnings: count(Severity::Warning),
        info: count(Severity::Info),
        waived: findings.iter().filter(|f| f.waiver.is_some()).count(),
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
        if let Some(w) = &f.waiver {
            println!("    waived by {} until {}: {}", w.owner, w.until, w.reason);
        }
    }
    let s = summarize(findings);
    let waived = match s.waived {
        0 => String::new(),
        n => format!(", {n} waived"),
    };
    println!(
        "\n{} error(s), {} warning(s), {} info{waived}",
        s.errors, s.warnings, s.info
    );
}

/// The machine-readable report, also used as audit evidence (`--evidence`).
pub fn render_json(findings: &[Finding], meta: &Meta) -> Result<String> {
    let report = JsonReport {
        header: Header::new(meta),
        summary: summarize(findings),
        findings,
    };
    Ok(serde_json::to_string_pretty(&report)?)
}
