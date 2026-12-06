mod finding;
mod git;
mod policy;
mod record;
mod report;
mod rules;
mod stats;

use anyhow::{Context, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use finding::Severity;
use record::{Label, LabelRecord, RunRecord};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

#[derive(Parser)]
#[command(
    name = "plumb",
    version,
    about = "Deterministic checks for changes made by AI coding agents"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check the current changes against a base ref
    Check(CheckArgs),
    /// Mark findings as useful, noise or expected; `plumb stats` uses the marks
    Label(LabelArgs),
    /// Summarise recorded runs and labels (the JSON form is safe to share)
    Stats(StatsArgs),
}

#[derive(Args)]
struct CheckArgs {
    /// Base ref to compare against (merge-base with HEAD).
    /// Default: the repository's default branch (origin/HEAD, main or master)
    #[arg(long)]
    base: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,

    /// Exit with code 1 if any finding has at least this severity
    #[arg(long, value_enum, default_value_t = Severity::Error)]
    fail_on: Severity,

    /// Policy file (default: plumb.toml as it is at the merge-base commit)
    #[arg(long)]
    policy: Option<PathBuf>,

    /// Also write the JSON evidence report to this file
    #[arg(long)]
    evidence: Option<PathBuf>,

    /// Append this run to the local run log (also enabled by PLUMB_RECORD=1)
    #[arg(long)]
    record: bool,

    /// Where the run log and labels live (default: `plumb` inside the git directory)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Args)]
struct LabelArgs {
    /// Finding ids or unique prefixes of at least 4 characters, as shown by
    /// `plumb check` (#a1b2c3d4) and `plumb stats`
    #[arg(required = true)]
    ids: Vec<String>,

    /// Your verdict
    #[arg(long = "as", value_enum)]
    label: Label,

    /// Optional free-text reason, kept in the labels file
    #[arg(long)]
    note: Option<String>,

    /// Where the run log and labels live (default: `plumb` inside the git directory)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Args)]
struct StatsArgs {
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,

    /// Include file paths, package names and ids in the JSON output.
    /// Without it the JSON holds only counts and timings
    #[arg(long)]
    include_names: bool,

    /// Where the run log and labels live (default: `plumb` inside the git directory)
    #[arg(long)]
    data_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum Format {
    Human,
    Json,
}

/// `PLUMB_RECORD` set to anything but empty or `0` turns recording on.
fn record_enabled(flag: bool) -> bool {
    flag || std::env::var_os("PLUMB_RECORD").is_some_and(|v| !v.is_empty() && v != "0")
}

fn data_dir_for(explicit: Option<&Path>) -> Result<PathBuf> {
    match explicit {
        Some(d) => Ok(d.to_path_buf()),
        None => git::data_dir(&git::repo_root()?),
    }
}

fn check(args: CheckArgs) -> Result<ExitCode> {
    let started = Instant::now();
    let base = match &args.base {
        Some(b) => b.clone(),
        None => {
            let b = git::default_base()?;
            eprintln!("plumb: no --base given, comparing against `{b}`");
            b
        }
    };
    let changes = git::collect_changes(&base)?;
    let loaded = policy::load(&changes.root, &changes.merge_base, args.policy.as_deref())?;
    let findings = rules::run_all(&changes, &loaded.policy)?;

    let meta = report::Meta {
        base: &base,
        merge_base: &changes.merge_base,
        head: &changes.head,
        policy_source: loaded.source,
        policy_sha256: loaded.sha256.as_deref(),
    };

    if let Some(path) = &args.evidence {
        std::fs::write(path, report::render_json(&findings, &meta)?)
            .with_context(|| format!("cannot write evidence to {}", path.display()))?;
    }

    match args.format {
        Format::Human => report::print_human(&findings),
        Format::Json => println!("{}", report::render_json(&findings, &meta)?),
    }

    let failed = findings.iter().any(|f| f.severity >= args.fail_on);

    if record_enabled(args.record) {
        let run = RunRecord {
            v: 1,
            ts: record::now_unix(),
            tool: env!("CARGO_PKG_VERSION").to_string(),
            base: base.clone(),
            merge_base: changes.merge_base.clone(),
            head: changes.head.clone(),
            policy_source: loaded.source.to_string(),
            files_changed: changes.files.len(),
            duration_ms: started.elapsed().as_millis() as u64,
            exit_code: if failed { 1 } else { 0 },
            findings: findings.iter().map(record::RecordedFinding::from).collect(),
        };
        let written = match &args.data_dir {
            Some(d) => Ok(d.clone()),
            None => git::data_dir(&changes.root),
        }
        .and_then(|dir| record::append(&dir, record::RUNS_FILE, &run));
        // A failed recording never changes the verdict of the check itself.
        if let Err(e) = written {
            eprintln!("plumb: warning: could not record this run: {e:#}");
        }
    }

    Ok(if failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    })
}

fn label(args: LabelArgs) -> Result<ExitCode> {
    let dir = data_dir_for(args.data_dir.as_deref())?;
    let (runs, _) = record::read_all::<RunRecord>(&dir, record::RUNS_FILE)?;
    let known = record::known_ids(&runs);
    // Resolve every id first, so a typo does not leave half the labels written.
    let ids = args
        .ids
        .iter()
        .map(|input| record::resolve_id(&known, input))
        .collect::<Result<Vec<String>>>()?;
    for id in &ids {
        let rec = LabelRecord {
            v: 1,
            ts: record::now_unix(),
            id: id.clone(),
            label: args.label,
            note: args.note.clone(),
        };
        record::append(&dir, record::LABELS_FILE, &rec)?;
        println!("{id} -> {}", args.label.as_str());
    }
    Ok(ExitCode::SUCCESS)
}

fn stats_command(args: StatsArgs) -> Result<ExitCode> {
    let dir = data_dir_for(args.data_dir.as_deref())?;
    let (runs, bad_runs) = record::read_all::<RunRecord>(&dir, record::RUNS_FILE)?;
    let (labels, bad_labels) = record::read_all::<LabelRecord>(&dir, record::LABELS_FILE)?;
    let skipped = bad_runs + bad_labels;

    match args.format {
        Format::Human => {
            if runs.is_empty() {
                println!(
                    "plumb: no recorded runs in {} (record them with `plumb check --record`)",
                    dir.display()
                );
            } else {
                // The terminal is yours: names and ids are shown so you can label.
                let s = stats::compute(&runs, &labels, skipped, true);
                print!("{}", stats::render_human(&s));
            }
        }
        Format::Json => {
            let s = stats::compute(&runs, &labels, skipped, args.include_names);
            println!("{}", serde_json::to_string_pretty(&s)?);
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run() -> Result<ExitCode> {
    match Cli::parse().command {
        Command::Check(args) => check(args),
        Command::Label(args) => label(args),
        Command::Stats(args) => stats_command(args),
    }
}

/// Exit codes: 0 = clean, 1 = findings at/above --fail-on, 2 = tool error.
fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("plumb: {e:#}");
            ExitCode::from(2)
        }
    }
}
