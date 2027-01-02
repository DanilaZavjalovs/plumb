mod filters;
mod finding;
mod git;
mod markdown;
mod objects;
mod policy;
mod prove;
mod record;
mod report;
mod rules;
mod stats;
mod waiver;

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
    /// Run the tests with and without the change: do the new ones catch the bug?
    /// This runs code of the project, unlike `check`
    Prove(ProveArgs),
    /// Create a plumb.toml with examples to choose from
    Init,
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

    /// Output format; `markdown` is a short summary for a pull request
    #[arg(long, value_enum, default_value_t = CheckFormat::Human)]
    format: CheckFormat,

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
struct ProveArgs {
    /// Base ref to compare against (merge-base with HEAD).
    /// Default: the repository's default branch (origin/HEAD, main or master)
    #[arg(long)]
    base: Option<String>,

    /// Glob of the files that belong to the tests; can be repeated.
    /// Default: `tests` under `[prove]` in the plumb.toml of the base branch
    #[arg(long, value_name = "GLOB")]
    tests: Vec<String>,

    /// Time for each of the two runs, with the setup [default: 15]
    #[arg(long, value_name = "MINUTES")]
    timeout_minutes: Option<f64>,

    /// Output format
    #[arg(long, value_enum, default_value_t = Format::Human)]
    format: Format,

    /// Also write the JSON report to this file
    #[arg(long)]
    evidence: Option<PathBuf>,

    /// Exit with code 1 if the verdict is `not-proven`, and with code 2 if it
    /// is `inconclusive`
    #[arg(long)]
    require_proven: bool,

    /// The test command. It must write TRX or JUnit XML reports to `{results}`.
    /// Default: `command` under `[prove]` in the plumb.toml of the base branch
    #[arg(last = true)]
    command: Vec<String>,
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

#[derive(Clone, Copy, ValueEnum)]
enum CheckFormat {
    Human,
    Json,
    Markdown,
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

fn base_or_default(given: &Option<String>) -> Result<String> {
    if let Some(base) = given {
        return Ok(base.clone());
    }
    let base = git::default_base()?;
    eprintln!("plumb: no --base given, comparing against `{base}`");
    Ok(base)
}

fn write_evidence(path: &Path, json: &str) -> Result<()> {
    std::fs::write(path, json)
        .with_context(|| format!("cannot write evidence to {}", path.display()))
}

fn prove(args: ProveArgs) -> Result<ExitCode> {
    let base = base_or_default(&args.base)?;
    let changes = git::collect_changes(&base)?;
    let loaded = policy::load_from_base(&changes)?;
    let options = prove::Options {
        command: args.command,
        tests: args.tests,
        timeout_minutes: args.timeout_minutes,
    };
    let result = prove::prove(&changes, options, loaded.policy.prove)?;
    let meta = report::Meta {
        base: &base,
        merge_base: &changes.merge_base,
        head: &changes.head,
        policy_source: loaded.source,
        policy_sha256: loaded.sha256.as_deref(),
    };
    let json = report::render_prove_json(&result, &meta)?;
    if let Some(path) = &args.evidence {
        write_evidence(path, &json)?;
    }
    match args.format {
        Format::Human => prove::print_human(&result),
        Format::Json => println!("{json}"),
    }
    Ok(match result.verdict {
        prove::Verdict::NotProven if args.require_proven => ExitCode::from(1),
        prove::Verdict::Inconclusive if args.require_proven => ExitCode::from(2),
        _ => ExitCode::SUCCESS,
    })
}

fn check(args: CheckArgs) -> Result<ExitCode> {
    let started = Instant::now();
    let base = base_or_default(&args.base)?;
    let changes = git::collect_changes(&base)?;
    let loaded = policy::load(&changes, args.policy.as_deref())?;
    let mut findings = rules::run_all(&changes, &loaded)?;
    waiver::apply(&mut findings, &loaded, waiver::today()?)?;

    let meta = report::Meta {
        base: &base,
        merge_base: &changes.merge_base,
        head: &changes.head,
        policy_source: loaded.source,
        policy_sha256: loaded.sha256.as_deref(),
    };

    if let Some(path) = &args.evidence {
        write_evidence(path, &report::render_json(&findings, &meta)?)?;
    }

    match args.format {
        CheckFormat::Human => report::print_human(&findings),
        CheckFormat::Json => println!("{}", report::render_json(&findings, &meta)?),
        CheckFormat::Markdown => print!("{}", markdown::render(&findings, &meta)),
    }

    let failed = findings
        .iter()
        .any(|f| f.waiver.is_none() && f.severity >= args.fail_on);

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

fn init() -> Result<ExitCode> {
    let root = git::repo_root()?;
    policy::create(&root)?;
    println!(
        "Created plumb.toml in {}\n\nEverything in it is switched off; plumb also works without it. Choose what you need\n\
         and commit the file. It counts for a change once it is in the base branch.\n\n\
         Next: plumb check",
        root.display()
    );
    Ok(ExitCode::SUCCESS)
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
        Command::Prove(args) => prove(args),
        Command::Init => init(),
        Command::Label(args) => label(args),
        Command::Stats(args) => stats_command(args),
    }
}

/// Exit codes: 0 = clean, 1 = findings at/above --fail-on, 2 = tool error.
/// For `prove`: see [`ProveArgs::require_proven`].
fn main() -> ExitCode {
    match run() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("plumb: {e:#}");
            ExitCode::from(2)
        }
    }
}
