//! End-to-end tests of `plumb check`, `label` and `stats`: run the real binary
//! against throwaway git repositories. They need `git` (2.28 or newer is not
//! required; the initial branch is set explicitly) on PATH.

mod common;

use common::{isolate, Repo};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `(rule, severity, file, message)` for every finding.
fn findings(report: &Value) -> Vec<(String, String, String, String)> {
    report["findings"]
        .as_array()
        .expect("findings array")
        .iter()
        .map(|f| {
            let s = |k: &str| f[k].as_str().unwrap_or_default().to_string();
            (s("rule"), s("severity"), s("file"), s("message"))
        })
        .collect()
}

fn has(report: &Value, rule: &str, severity: &str, file: &str, message_part: &str) -> bool {
    findings(report)
        .iter()
        .any(|(r, s, f, m)| r == rule && s == severity && f == file && m.contains(message_part))
}

/// The findings with one code, with all their fields.
fn with_code<'a>(report: &'a Value, code: &str) -> Vec<&'a Value> {
    let all = report["findings"].as_array().expect("findings array");
    all.iter().filter(|f| f["code"] == code).collect()
}

const PRICING_POLICY: &str = r#"[[protected]]
path = "src/Pricing/**"
owner = "Head of Pricing"
reason = "Rating engine"
severity = "error"
"#;

fn csproj(packages: &[(&str, &str)]) -> String {
    let items: String = packages
        .iter()
        .map(|(id, v)| format!("    <PackageReference Include=\"{id}\" Version=\"{v}\" />\n"))
        .collect();
    format!(
        "<Project Sdk=\"Microsoft.NET.Sdk\">\n  <ItemGroup>\n{items}  </ItemGroup>\n</Project>\n"
    )
}

fn check_json(repo: &Repo) -> (i32, Value) {
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_ne!(run.code, 2, "stderr: {}", run.stderr);
    (run.code, run.json())
}

/// `(code, severity, file)` for every finding.
fn codes(report: &Value) -> Vec<(&str, &str, &str)> {
    report["findings"]
        .as_array()
        .expect("findings array")
        .iter()
        .map(|f| {
            let s = |k: &str| f[k].as_str().unwrap_or_default();
            (s("code"), s("severity"), s("file"))
        })
        .collect()
}

// ---------------------------------------------------------------- basics

#[test]
fn clean_branch_has_no_findings() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(run.stdout.contains("no findings"));
}

#[test]
fn default_base_is_detected() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".github/workflows/ci.yml", "on: push\n");
    let run = repo.plumb(&["check"]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    assert!(run.stderr.contains("comparing against `main`"));
    assert!(run.stdout.contains("risky-file"));
}

#[test]
fn markdown_is_a_summary_with_the_same_exit_code() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    let markdown = || repo.plumb(&["check", "--base", "main", "--format", "markdown"]);
    let run = markdown();
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(run.stdout.starts_with("### plumb: no findings\n"));

    repo.write(".github/workflows/@team #1.yml", "on: push\n");
    repo.write("global.json", "{}");
    let run = markdown();
    assert_eq!(run.code, 1);
    assert!(run.stdout.starts_with("### plumb: 1 error, 1 warning\n"));
    let error = "- `.github/workflows/@team #1.yml`: file added: CI workflows";
    assert!(run.stdout.contains(error), "{}", run.stdout);
}

#[test]
fn untracked_workflow_is_flagged() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".github/workflows/ci.yml", "on: push\n");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1);
    let report = run.json();
    assert!(has(
        &report,
        "risky-file",
        "error",
        ".github/workflows/ci.yml",
        "added"
    ));
}

#[test]
fn committed_changes_on_the_branch_are_included() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".mcp.json", "{}");
    repo.commit("agent work");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1);
    assert!(has(
        &run.json(),
        "risky-file",
        "error",
        ".mcp.json",
        "added"
    ));
}

#[test]
fn missing_base_ref_is_a_tool_error() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    let run = repo.plumb(&["check", "--base", "does-not-exist"]);
    assert_eq!(run.code, 2);
    assert!(run.stderr.starts_with("plumb:"), "stderr: {}", run.stderr);
}

#[test]
fn outside_a_repository_is_a_tool_error() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plumb"));
    isolate(&mut cmd, dir.path());
    let out = cmd
        .current_dir(dir.path())
        // Stop git from finding a repository in a parent directory.
        .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
        .args(["check", "--base", "main"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn fail_on_controls_the_exit_code() {
    let repo = Repo::new(&[("global.json", "{}\n")]);
    repo.branch("feature");
    repo.write("global.json", "{ \"sdk\": {} }\n");

    let default = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(default.code, 0, "a warning must not fail by default");
    assert!(has(
        &default.json(),
        "risky-file",
        "warning",
        "global.json",
        ""
    ));

    let strict = repo.plumb(&["check", "--base", "main", "--fail-on", "warning"]);
    assert_eq!(strict.code, 1);
}

#[test]
fn evidence_file_is_written() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write("nuget.config", "<configuration/>");
    // Outside the repository, so it does not show up as an untracked file.
    let out_dir = tempfile::tempdir().unwrap();
    let evidence: PathBuf = out_dir.path().join("evidence.json");
    let run = repo.plumb(&[
        "check",
        "--base",
        "main",
        "--evidence",
        evidence.to_str().unwrap(),
    ]);
    assert_eq!(run.code, 1);
    let saved: Value = serde_json::from_str(&fs::read_to_string(&evidence).unwrap()).unwrap();
    assert_eq!(saved["version"], 1);
    assert_eq!(saved["tool"]["name"], "plumb");
    assert_eq!(saved["git"]["base"], "main");
    assert!(saved["summary"]["errors"].as_u64().unwrap() >= 1);
}

#[test]
fn output_is_deterministic() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".github/workflows/ci.yml", "on: push\n");
    repo.write("nuget.config", "<configuration/>");
    repo.write(
        "src/App/App.csproj",
        &csproj(&[("Contoso.Widgets", "1.0.0")]),
    );
    let args = ["check", "--base", "main", "--format", "json"];
    let a = findings(&repo.plumb(&args).json());
    let b = findings(&repo.plumb(&args).json());
    assert_eq!(a, b);
}

// ---------------------------------------------------------------- policy

#[test]
fn deleted_file_in_a_protected_area_is_flagged() {
    let repo = Repo::new(&[
        ("plumb.toml", PRICING_POLICY),
        ("src/Pricing/Rates.cs", "class Rates {}"),
    ]);
    repo.branch("feature");
    repo.remove("src/Pricing/Rates.cs");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1);
    assert!(has(
        &run.json(),
        "protected-path",
        "error",
        "src/Pricing/Rates.cs",
        "deleted"
    ));
}

#[test]
fn a_change_cannot_weaken_the_policy_it_is_checked_against() {
    let repo = Repo::new(&[
        ("plumb.toml", PRICING_POLICY),
        ("src/Pricing/Rates.cs", "class Rates {}"),
    ]);
    repo.branch("feature");
    // The agent empties the policy and edits the protected file.
    repo.write("plumb.toml", "");
    repo.write("src/Pricing/Rates.cs", "class Rates { int X; }");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1);
    let report = run.json();
    assert_eq!(report["policy"]["source"], "base");
    assert!(has(
        &report,
        "protected-path",
        "error",
        "src/Pricing/Rates.cs",
        "modified"
    ));
    assert!(has(
        &report,
        "risky-file",
        "error",
        "plumb.toml",
        "modified"
    ));
}

#[test]
fn a_policy_introduced_in_the_same_change_applies_from_the_worktree() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write("plumb.toml", PRICING_POLICY);
    repo.write("src/Pricing/New.cs", "class N {}");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    let report = run.json();
    assert_eq!(report["policy"]["source"], "worktree");
    assert!(has(
        &report,
        "protected-path",
        "error",
        "src/Pricing/New.cs",
        "added"
    ));
    assert!(has(&report, "risky-file", "error", "plumb.toml", "added"));
}

#[test]
fn a_broken_policy_is_a_tool_error() {
    let repo = Repo::new(&[(
        "plumb.toml",
        "[[protected]]\npath = \"a\"\nowner = \"b\"\nsevrity = \"error\"\n",
    )]);
    repo.branch("feature");
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 2);
    assert!(
        run.stderr.contains("invalid plumb.toml"),
        "stderr: {}",
        run.stderr
    );
}

#[test]
fn init_creates_a_policy_that_changes_nothing_yet() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    // Also from a folder below the root.
    let run = repo.plumb_in("src", &["init"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(run.stdout.contains("plumb.toml"));
    let text = fs::read_to_string(repo.path().join("plumb.toml")).unwrap();
    assert!(text.contains("#[[protected]]"));
    repo.commit("policy");
    repo.branch("feature");
    repo.write("src/Pricing/a.cs", "class A {}");
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(report["policy"]["source"], "base");
    assert!(findings(&report).is_empty());
}

#[test]
fn init_never_touches_an_existing_policy() {
    for text in [PRICING_POLICY, "", "[[broken"] {
        let repo = Repo::new(&[("plumb.toml", text)]);
        let run = repo.plumb(&["init"]);
        assert_eq!(run.code, 2, "{}", run.stdout);
        assert!(run.stderr.contains("already exists"), "{}", run.stderr);
        let now = fs::read_to_string(repo.path().join("plumb.toml")).unwrap();
        assert_eq!(now, text);
    }
}

#[test]
fn init_needs_a_repository() {
    let dir = tempfile::tempdir().unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plumb"));
    isolate(&mut cmd, dir.path());
    cmd.env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap());
    let out = cmd.arg("init").current_dir(dir.path()).output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

// ----------------------------------------------------------------- nuget

#[test]
fn nuget_changes_are_classified() {
    let base_proj = csproj(&[("Newtonsoft.Json", "13.0.1"), ("Dapper", "2.1.35")]);
    let repo = Repo::new(&[
        ("plumb.toml", "[nuget]\nblock = [\"Evil.Pkg\"]\n"),
        ("src/App/App.csproj", base_proj.as_str()),
    ]);
    repo.branch("feature");

    // App.csproj: bump one package, downgrade another, add four new ones.
    repo.write(
        "src/App/App.csproj",
        &csproj(&[
            ("Newtonsoft.Json", "13.0.3"),
            ("Dapper", "2.0.0"),
            ("Serilog", "3.1.1"),
            ("Newtonsoft.Jsonn", "1.0.0"),
            ("Evil.Pkg", "1.0.0"),
            ("Newtonsoft.J\u{0455}on", "1.0.0"),
        ]),
    );
    // A new project that reuses a package the repository already has.
    repo.write(
        "src/Other/Other.csproj",
        &csproj(&[("Newtonsoft.Json", "13.0.1")]),
    );

    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let report = run.json();
    let app = "src/App/App.csproj";

    assert!(has(
        &report,
        "nuget-package",
        "info",
        app,
        "upgraded 13.0.1 -> 13.0.3"
    ));
    assert!(has(
        &report,
        "nuget-package",
        "warning",
        app,
        "downgraded 2.1.35 -> 2.0.0"
    ));
    assert!(has(
        &report,
        "nuget-package",
        "warning",
        app,
        "new package `Serilog` 3.1.1"
    ));
    assert!(has(
        &report,
        "nuget-package",
        "warning",
        app,
        "looks like the popular package `Newtonsoft.Json`"
    ));
    assert!(has(
        &report,
        "nuget-package",
        "error",
        app,
        "blocked by policy"
    ));
    assert!(has(&report, "nuget-package", "error", app, "non-ASCII"));
    assert!(has(
        &report,
        "nuget-package",
        "info",
        "src/Other/Other.csproj",
        "already used elsewhere"
    ));
}

#[test]
fn nuget_findings_carry_line_numbers() {
    let base_proj = csproj(&[("Dapper", "2.1.35")]);
    let repo = Repo::new(&[("src/App/App.csproj", base_proj.as_str())]);
    repo.branch("feature");
    repo.write(
        "src/App/App.csproj",
        &csproj(&[("Dapper", "2.1.35"), ("Contoso.Widgets", "1.0.0")]),
    );
    let report = repo
        .plumb(&["check", "--base", "main", "--format", "json"])
        .json();
    let f = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["rule"] == "nuget-package")
        .expect("a nuget-package finding");
    // <Project> is line 1, <ItemGroup> line 2, Dapper line 3, the new item line 4.
    assert_eq!(f["line"], 4);
}

#[test]
fn unchanged_packages_in_a_touched_project_are_not_reported() {
    let base_proj = csproj(&[("Dapper", "2.1.35")]);
    let repo = Repo::new(&[("src/App/App.csproj", base_proj.as_str())]);
    repo.branch("feature");
    // Only a comment changes; no package item changes.
    let text = format!("{base_proj}<!-- touched -->\n");
    repo.write("src/App/App.csproj", &text);
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    assert!(findings(&run.json()).is_empty());
}

#[test]
fn central_package_management_files_are_checked() {
    let props = |v: &str| {
        format!(
            "<Project>\n  <ItemGroup>\n    <PackageVersion Include=\"Dapper\" Version=\"{v}\" />\n  </ItemGroup>\n</Project>\n"
        )
    };
    let base_props = props("2.0.0");
    let repo = Repo::new(&[("Directory.Packages.props", base_props.as_str())]);
    repo.branch("feature");
    repo.write("Directory.Packages.props", &props("2.1.35"));
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    // Only info-level findings: an ordinary upgrade must not fail the run.
    assert_eq!(run.code, 0, "stderr: {}", run.stderr);
    let report = run.json();
    assert!(has(
        &report,
        "nuget-package",
        "info",
        "Directory.Packages.props",
        "upgraded 2.0.0 -> 2.1.35"
    ));
    assert!(has(
        &report,
        "risky-file",
        "info",
        "Directory.Packages.props",
        ""
    ));
}

#[test]
fn an_unparseable_project_file_is_reported_not_ignored() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write("src/App/App.csproj", "<Project><ItemGroup></Project>");
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert!(has(
        &run.json(),
        "nuget-package",
        "warning",
        "src/App/App.csproj",
        "cannot parse"
    ));
}

const BLOCK_POLICY: &str = "[nuget]\nblock = [\"Evil.Pkg\"]\n";

#[test]
fn a_blocked_package_inside_an_include_list_is_found() {
    let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY), ("App.csproj", &csproj(&[]))]);
    repo.branch("feature");
    repo.write(
        "App.csproj",
        &csproj(&[("Good.One; Evil.Pkg ;", "1.0"), ("Good.Two", "1.0")]),
    );
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    let report = run.json();
    assert!(
        has(
            &report,
            "nuget-package",
            "error",
            "App.csproj",
            "package `Evil.Pkg` is blocked"
        ),
        "{report:#}"
    );
    assert_eq!(run.code, 1);
    // One finding for each of the three packages, none for the empty entry.
    assert_eq!(findings(&report).len(), 3, "{report:#}");
}

/// UTF-16 with a byte order mark, as some Windows tools save files.
fn utf16(text: &str, big_endian: bool) -> Vec<u8> {
    let to_bytes = if big_endian {
        u16::to_be_bytes
    } else {
        u16::to_le_bytes
    };
    std::iter::once(0xFEFF)
        .chain(text.encode_utf16())
        .flat_map(to_bytes)
        .collect()
}

#[test]
fn utf16_projects_are_checked() {
    for big_endian in [false, true] {
        let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY)]);
        repo.write_bytes(
            "App.csproj",
            &utf16(&csproj(&[("Dapper", "2.1.0")]), big_endian),
        );
        repo.commit("project in UTF-16");
        repo.branch("feature");
        repo.write_bytes(
            "App.csproj",
            &utf16(
                &csproj(&[("Dapper", "2.1.0"), ("Evil.Pkg", "1.0.0")]),
                big_endian,
            ),
        );
        let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
        let report = run.json();
        assert_eq!(run.code, 1, "{report:#}");
        assert!(
            has(
                &report,
                "nuget-package",
                "error",
                "App.csproj",
                "`Evil.Pkg` is blocked"
            ),
            "{report:#}"
        );
        // The version from git is decoded too: `Dapper` is not new.
        assert_eq!(findings(&report).len(), 1, "{report:#}");
    }
}

#[test]
fn a_utf16_nuget_config_is_checked() {
    let config = |extra: &str| {
        format!(
            "<configuration><packageSources><add key=\"nuget.org\" value=\"https://api.nuget.org/v3/index.json\" />{extra}</packageSources></configuration>"
        )
    };
    for big_endian in [false, true] {
        let repo = Repo::new(&[("src/a.cs", "class A {}")]);
        repo.write_bytes("nuget.config", &utf16(&config(""), big_endian));
        repo.commit("config in UTF-16");
        repo.branch("feature");
        let evil = "<add key=\"evil\" value=\"http://evil.example/index.json\" />";
        repo.write_bytes("nuget.config", &utf16(&config(evil), big_endian));
        let report = repo
            .plumb(&["check", "--base", "main", "--format", "json"])
            .json();
        assert!(
            has(
                &report,
                "nuget-source",
                "error",
                "nuget.config",
                "http://evil.example/index.json"
            ),
            "{report:#}"
        );
        // Plus `risky-file`; nuget.org is known from the base.
        assert_eq!(findings(&report).len(), 2, "{report:#}");
    }
}

#[test]
fn package_downloads_are_checked() {
    let project = |items: &str| format!("<Project><ItemGroup>{items}</ItemGroup></Project>");
    let repo = Repo::new(&[
        ("plumb.toml", BLOCK_POLICY),
        (
            "App.csproj",
            &project(
                "<PackageDownload Include=\"Tool.Old\" Version=\"[2.0.0]\" />\
                 <PackageDownload Include=\"Tool.Same\" Version=\"[1.0.0]\" />\
                 <PackageDownload Include=\"Tool.Same\" Version=\"[2.0.0]\" />",
            ),
        ),
    ]);
    repo.branch("feature");
    repo.write(
        "App.csproj",
        &project(
            "<PackageDownload Include=\"Tool.Old\" Version=\"[1.0.0]\" />\
             <PackageDownload Include=\"Tool.Same\" Version=\"[1.0.0]\" />\
             <PackageDownload Include=\"Tool.Same\" Version=\"[2.0.0]\" />\
             <PackageDownload Include=\"Evil.Pkg\" Version=\"[1.0.0];[2.0.0]\" />",
        ),
    );
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    let report = run.json();
    let found = |severity: &str, message: &str| {
        has(&report, "nuget-package", severity, "App.csproj", message)
    };
    assert_eq!(run.code, 1);
    assert!(found("error", "`Evil.Pkg` is blocked"), "{report:#}");
    assert!(
        found("warning", "downgraded [2.0.0] -> [1.0.0]"),
        "{report:#}"
    );
    // Two items for the same package, both unchanged: nothing to say.
    assert_eq!(findings(&report).len(), 2, "{report:#}");
}

#[test]
fn a_changed_version_override_is_reported() {
    let project = |over: &str| {
        format!(
            "<Project><ItemGroup><PackageReference Include=\"Dapper\" Version=\"2.1.0\" VersionOverride=\"{over}\" /></ItemGroup></Project>"
        )
    };
    let repo = Repo::new(&[("App.csproj", &project("2.1.0"))]);
    repo.branch("feature");
    repo.write("App.csproj", &project("1.50.0"));
    let report = repo
        .plumb(&["check", "--base", "main", "--format", "json"])
        .json();
    assert!(
        has(
            &report,
            "nuget-package",
            "warning",
            "App.csproj",
            "downgraded 2.1.0 -> 1.50.0"
        ),
        "{report:#}"
    );
}

#[test]
fn works_from_a_subdirectory() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".github/workflows/ci.yml", "on: push\n");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_plumb"));
    isolate(&mut cmd, repo.path());
    let out = cmd
        .current_dir(repo.path().join("src"))
        .args(["check", "--base", "main", "--format", "json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(has(
        &report,
        "risky-file",
        "error",
        ".github/workflows/ci.yml",
        "added"
    ));
}

// ----------------------------------------------------------- nuget-source

// ------------------------------------------------- MSBuild escapes

#[test]
fn an_escaped_package_name_does_not_pass_the_block_list() {
    let names = [
        "%45vil.Pkg",
        "Evil%2EPkg",
        "Evil%2epkg",
        "%45%76%69%6C%2E%50%6B%67",
        "%20Evil.Pkg%20",
        "Dapper;%45vil.Pkg",
    ];
    for name in names {
        let repo = Repo::new(&[
            ("plumb.toml", BLOCK_POLICY),
            ("App.csproj", &csproj(&[("Dapper", "2.1.0")])),
        ]);
        repo.branch("feature");
        repo.write("App.csproj", &csproj(&[(name, "2.1.0")]));
        let (code, report) = check_json(&repo);
        let blocked = with_code(&report, "nuget.blocked");
        assert_eq!(blocked.len(), 1, "{name}: {report:#}");
        assert_eq!(blocked[0]["severity"], "error");
        assert_eq!(code, 1, "{name}");
    }
}

#[test]
fn escapes_are_read_as_msbuild_reads_them() {
    // The name in the project, and the only package it means.
    let names = [
        // An escaped semicolon is part of the name, not a separator.
        ("Good.Pkg%3BEvil.Pkg", "Good.Pkg;Evil.Pkg"),
        // Decoded once, not twice.
        ("%2545vil.Pkg", "%45vil.Pkg"),
        // Not two hexadecimal digits: stays as it is.
        ("Evil%.Pkg%4", "Evil%.Pkg%4"),
        ("Evil%2GPkg", "Evil%2GPkg"),
    ];
    for (written, meant) in names {
        let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY), ("App.csproj", &csproj(&[]))]);
        repo.branch("feature");
        repo.write("App.csproj", &csproj(&[(written, "1.0.0")]));
        let (code, report) = check_json(&repo);
        let all = report["findings"].as_array().unwrap();
        assert_eq!(all.len(), 1, "{written}: {report:#}");
        assert_eq!(all[0]["code"], "nuget.new-package", "{written}");
        assert_eq!(all[0]["subject"], meant, "{written}");
        assert_eq!(code, 0, "{written}");
    }
}

#[test]
fn an_escape_can_be_a_letter_outside_ascii() {
    let repo = Repo::new(&[("App.csproj", &csproj(&[]))]);
    repo.branch("feature");
    repo.write("App.csproj", &csproj(&[("Caf%E9", "1.0.0")]));
    let (_, report) = check_json(&repo);
    let found = with_code(&report, "nuget.non-ascii");
    assert_eq!(found.len(), 1, "{report:#}");
    assert_eq!(found[0]["subject"], "Caf\u{e9}");
}

#[test]
fn an_escaped_version_is_compared_by_what_it_means() {
    let repo = Repo::new(&[("App.csproj", &csproj(&[("Dapper", "2.1.0")]))]);
    repo.branch("feature");
    repo.write("App.csproj", &csproj(&[("Dapper", "2%2E1%2E0")]));
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), [], "the same version");
    repo.write("App.csproj", &csproj(&[("Dapper", "2.%2A")]));
    let (_, report) = check_json(&repo);
    let floating = with_code(&report, "nuget.floating");
    assert_eq!(floating.len(), 1, "{report:#}");
}

// ------------------------------------- *.proj and names by expression

#[test]
fn packages_in_a_proj_file_are_checked() {
    let repo = Repo::new(&[
        ("plumb.toml", BLOCK_POLICY),
        ("App.csproj", &csproj(&[])),
        ("build/Tools.proj", &csproj(&[("Known.Lib", "1.0.0")])),
    ]);
    repo.branch("feature");
    repo.write(
        "build/Tools.proj",
        &csproj(&[("Known.Lib", "1.0.0"), ("Evil.Pkg", "1.0.0")]),
    );
    // What a `.proj` used at the base is known.
    repo.write("App.csproj", &csproj(&[("Known.Lib", "1.0.0")]));
    let (code, report) = check_json(&repo);
    let want = [
        ("nuget.blocked", "error", "build/Tools.proj"),
        ("nuget.new-known", "info", "App.csproj"),
    ];
    assert_eq!(codes(&report), want, "{report:#}");
    assert_eq!(code, 1);
}

/// MSBuild reads `App.csproj.user` together with `App.csproj`, and a database
/// project can have packages like any other.
#[test]
fn packages_in_user_files_and_database_projects_are_checked() {
    let files = [
        "src/App.csproj.user",
        "src/App.fsproj.user",
        "src/App.vbproj.user",
        "build/Tools.proj.user",
        "db/Shop.sqlproj",
        "db/Shop.sqlproj.user",
        "Old.CSPROJ.User",
    ];
    for file in files {
        for is_new in [true, false] {
            let old = csproj(&[("Known.Lib", "1.0.0")]);
            let mut before = vec![("plumb.toml", BLOCK_POLICY), ("Lib.csproj", &old)];
            if !is_new {
                before.push((file, &old));
            }
            let repo = Repo::new(&before);
            repo.branch("feature");
            repo.write(
                file,
                &csproj(&[("Known.Lib", "1.0.0"), ("Evil.Pkg", "1.0.0")]),
            );
            let (code, report) = check_json(&repo);
            let mut want = vec![("nuget.blocked", "error", file)];
            if is_new {
                want.push(("nuget.new-known", "info", file));
            }
            assert_eq!(codes(&report), want, "{file}, new: {is_new}: {report:#}");
            assert_eq!(code, 1);
        }
    }
}

#[test]
fn a_package_in_a_user_file_or_a_database_project_is_known() {
    for file in ["src/App.csproj.user", "db/Shop.sqlproj"] {
        let used = csproj(&[("Known.Lib", "1.0.0")]);
        let repo = Repo::new(&[(file, &used), ("Lib.csproj", &csproj(&[]))]);
        repo.branch("feature");
        repo.write("Lib.csproj", &used);
        let (_, report) = check_json(&repo);
        let want = [("nuget.new-known", "info", "Lib.csproj")];
        assert_eq!(codes(&report), want, "{file}: {report:#}");
    }
}

/// What Visual Studio and SSDT write into these files all the time.
#[test]
fn usual_changes_of_user_files_and_database_projects_are_silent() {
    let user = |profile: &str| {
        format!(
            "<Project ToolsVersion=\"Current\" xmlns=\"http://schemas.microsoft.com/developer/msbuild/2003\">\n  \
             <PropertyGroup>\n    <ActiveDebugProfile>{profile}</ActiveDebugProfile>\n  \
             </PropertyGroup>\n</Project>\n"
        )
    };
    let database = |table: &str| {
        format!(
            "<Project Sdk=\"Microsoft.Build.Sql/1.0.0\">\n  <ItemGroup>\n    \
             <Build Include=\"{table}.sql\" />\n    \
             <PackageReference Include=\"Known.Dacpac\" Version=\"1.0.0\" />\n  \
             </ItemGroup>\n</Project>\n"
        )
    };
    let repo = Repo::new(&[
        ("App.csproj.user", &user("http")),
        ("Shop.sqlproj", &database("Orders")),
        ("notes.user", "not a project"),
    ]);
    repo.branch("feature");
    repo.write("App.csproj.user", &user("https"));
    repo.write("Shop.sqlproj", &database("Customers"));
    repo.write("notes.user", "<still not a project");
    repo.write("New.csproj.user", &user("IIS Express"));
    let (code, report) = check_json(&repo);
    assert_eq!(codes(&report), [], "{report:#}");
    assert_eq!(code, 0);
}

#[test]
fn a_name_from_an_expression_is_not_called_a_new_package() {
    let names = [
        "$(Prefix).Pkg",
        "@(MyPackages)",
        "$(Name.Replace('_', '.'))",
        "$([MSBuild]::Unescape('Evil%2EPkg'))",
    ];
    for name in names {
        let repo = Repo::new(&[
            ("App.csproj", &csproj(&[])),
            ("Other.csproj", &csproj(&[(name, "1.0.0")])),
        ]);
        repo.branch("feature");
        let (_, report) = check_json(&repo);
        assert_eq!(codes(&report), [], "{name}, unchanged");
        // Used elsewhere, but it can mean another package here.
        repo.write("App.csproj", &csproj(&[(name, "1.0.0")]));
        let (code, report) = check_json(&repo);
        let want = [("nuget.unresolved-name", "warning", "App.csproj")];
        assert_eq!(codes(&report), want, "{name}: {report:#}");
        assert_eq!(report["findings"][0]["subject"], name);
        let message = report["findings"][0]["message"].as_str().unwrap();
        assert!(message.contains("could not be determined"), "{message}");
        assert!(!message.contains("new package"), "{message}");
        assert_eq!(code, 0);
    }
}

#[test]
fn an_expression_in_a_list_does_not_hide_the_other_names() {
    let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY), ("App.csproj", &csproj(&[]))]);
    repo.branch("feature");
    // The last one is an escaped `$`: a strange name, but not an expression.
    let list = "$(More);Evil.Pkg;%24(X)";
    repo.write("App.csproj", &csproj(&[(list, "1.0.0")]));
    let (_, report) = check_json(&repo);
    let want = [
        ("nuget.blocked", "error", "App.csproj"),
        ("nuget.unresolved-name", "warning", "App.csproj"),
        ("nuget.new-package", "warning", "App.csproj"),
    ];
    assert_eq!(codes(&report), want, "{report:#}");
}

#[test]
fn a_semicolon_inside_an_expression_does_not_hide_a_package() {
    let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY), ("App.csproj", &csproj(&[]))]);
    repo.branch("feature");
    repo.write(
        "App.csproj",
        &csproj(&[("$(X.Replace(';', '.'))", "1.0.0")]),
    );
    let (_, report) = check_json(&repo);
    let unresolved = ("nuget.unresolved-name", "warning", "App.csproj");
    assert_eq!(codes(&report), [unresolved], "{report:#}");
    // The parentheses match only if one ignores the quotes.
    let list = "$(A.Replace('(', ''));Evil.Pkg;$(B.Replace(')', ''))";
    repo.write("App.csproj", &csproj(&[(list, "1.0.0")]));
    let (_, report) = check_json(&repo);
    let blocked = ("nuget.blocked", "error", "App.csproj");
    assert_eq!(codes(&report), [blocked, unresolved, unresolved]);
}

#[test]
fn an_expression_can_be_allowed_by_the_policy() {
    let policy = "[nuget]\nallow = [\"$(CompanyPrefix).Core\"]\n";
    let repo = Repo::new(&[("plumb.toml", policy), ("App.csproj", &csproj(&[]))]);
    repo.branch("feature");
    repo.write("App.csproj", &csproj(&[("$(CompanyPrefix).Core", "1.0.0")]));
    let (_, report) = check_json(&repo);
    let want = [("nuget.new-allowed", "info", "App.csproj")];
    assert_eq!(codes(&report), want, "{report:#}");
}

// ------------------------------------------------ reading from git

#[test]
fn projects_with_unusual_names_are_read_from_the_base() {
    let repo = Repo::new(&[("App.csproj", &csproj(&[]))]);
    let names: [&[u8]; 6] = [
        b"new\nline.csproj",
        b"tab\there.csproj",
        b"\"quoted\" name.csproj",
        b" space .csproj",
        "\u{17c}\u{f3}\u{142}w.csproj".as_bytes(),
        b"latin1-\xe9.csproj",
    ];
    let packages: Vec<String> = (0..names.len()).map(|i| format!("Known.Lib{i}")).collect();
    for (name, package) in names.iter().zip(&packages) {
        repo.stage_only(name, &csproj(&[(package, "1.0.0")]));
    }
    repo.git(&["commit", "-q", "-m", "projects"]);
    repo.branch("feature");
    let all: Vec<(&str, &str)> = packages.iter().map(|p| (p.as_str(), "1.0.0")).collect();
    repo.write("App.csproj", &csproj(&all));
    let (_, report) = check_json(&repo);
    // Every package was found at the base, so none of them is new.
    let want = vec![("nuget.new-known", "info", "App.csproj"); names.len()];
    assert_eq!(codes(&report), want, "{report:#}");
}

#[test]
fn a_changed_project_with_a_line_break_in_its_name_is_checked() {
    let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY)]);
    let name = "new\nline.csproj";
    repo.stage_only(name.as_bytes(), &csproj(&[("Dapper", "2.1.0")]));
    repo.git(&["commit", "-q", "-m", "project"]);
    repo.branch("feature");
    repo.stage_only(
        name.as_bytes(),
        &csproj(&[("Dapper", "2.1.0"), ("Evil.Pkg", "1.0.0")]),
    );
    repo.git(&["commit", "-q", "-m", "agent work"]);
    let (code, report) = check_json(&repo);
    // `Dapper` is not reported: the base version was read as well.
    assert_eq!(
        codes(&report),
        [("nuget.blocked", "error", name)],
        "{report:#}"
    );
    assert_eq!(code, 1);
}

#[test]
fn a_changed_project_whose_name_is_not_utf8_is_not_passed_as_clean() {
    let repo = Repo::new(&[("plumb.toml", BLOCK_POLICY)]);
    repo.branch("feature");
    repo.stage_only(b"latin1-\xe9.csproj", &csproj(&[("Evil.Pkg", "1.0.0")]));
    repo.git(&["commit", "-q", "-m", "agent work"]);
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 2, "stdout: {}", run.stdout);
    assert!(run.stderr.contains("not valid UTF-8"), "{}", run.stderr);
}

#[test]
fn large_and_empty_files_are_read_from_the_base() {
    // More than any pipe holds, with the package behind the padding.
    let padding = format!("\n<!-- {} -->\n", "x".repeat(400_000));
    let large = |package: &str| csproj(&[(package, "1.0.0")]).replacen('\n', &padding, 1);
    let repo = Repo::new(&[
        ("App.csproj", &csproj(&[])),
        ("a/Large1.csproj", &large("Known.One")),
        ("b/Empty.csproj", ""),
        ("c/Large2.csproj", &large("Known.Two")),
        ("d/Small.csproj", &csproj(&[("Known.Three", "1.0.0")])),
    ]);
    repo.branch("feature");
    repo.write(
        "App.csproj",
        &csproj(&[
            ("Known.One", "1.0.0"),
            ("Known.Two", "1.0.0"),
            ("Known.Three", "1.0.0"),
            ("Brand.New", "1.0.0"),
        ]),
    );
    let (_, report) = check_json(&repo);
    assert_eq!(
        codes(&report),
        [
            ("nuget.new-package", "warning", "App.csproj"),
            ("nuget.new-known", "info", "App.csproj"),
            ("nuget.new-known", "info", "App.csproj"),
            ("nuget.new-known", "info", "App.csproj"),
        ],
        "{report:#}"
    );
}

#[test]
fn a_damaged_repository_is_a_tool_error() {
    for damage in ["missing", "corrupt"] {
        let other = csproj(&[("Known.Lib", "1.0.0")]);
        let repo = Repo::new(&[("App.csproj", &csproj(&[])), ("Other.csproj", &other)]);
        repo.branch("feature");
        repo.write("App.csproj", &csproj(&[("Known.Lib", "1.0.0")]));
        let id = repo.git_input(&["hash-object", "--stdin"], other.as_bytes());
        let object = repo
            .path()
            .join(format!(".git/objects/{}/{}", &id[..2], &id[2..]));
        fs::rename(&object, repo.path().join(".git/moved-away")).unwrap();
        if damage == "corrupt" {
            fs::write(&object, "not a git object").unwrap();
        }
        let run = repo.plumb(&["check", "--base", "main"]);
        // Not "new package": nobody knows what is in `Other.csproj`.
        assert_eq!(run.code, 2, "{damage}: {}", run.stdout);
        assert!(!run.stderr.contains("partial clone"), "{}", run.stderr);
        assert!(run.stderr.contains(&id), "{damage}: {}", run.stderr);
        assert!(run.stdout.is_empty(), "{damage}: {}", run.stdout);
    }
}

// ----------------------------------------------------- partial clones

/// A clone of branch `feature` that has only the file versions in its working
/// tree, as `git clone --filter=blob:none` makes it.
fn partial_clone(origin: &Repo) -> Repo {
    origin.git(&["config", "uploadpack.allowFilter", "true"]);
    let clone = Repo {
        dir: tempfile::tempdir().expect("temp dir"),
    };
    let url = format!("file://{}", origin.path().display()).replace('\\', "/");
    let filter = "--filter=blob:none";
    clone.git(&["clone", "-q", filter, "-b", "feature", &url, "."]);
    clone
}

/// Objects that git knows about but does not have; asking does not fetch them.
fn missing_objects(repo: &Repo) -> Vec<String> {
    let args = ["rev-list", "--objects", "--all", "--missing=print"];
    let listed = repo.git_input(&args, b"");
    let missing = listed.lines().filter_map(|l| l.strip_prefix('?'));
    missing.map(String::from).collect()
}

#[test]
fn a_partial_clone_is_not_completed_over_the_network() {
    let origin = Repo::new(&[("App.csproj", &csproj(&[("Dapper", "2.1.0")]))]);
    origin.branch("feature");
    origin.write(
        "App.csproj",
        &csproj(&[("Dapper", "2.1.0"), ("Brand.New", "1.0.0")]),
    );
    origin.commit("agent work");

    let clone = partial_clone(&origin);
    let missing = missing_objects(&clone);
    assert_eq!(missing.len(), 1, "the base version of App.csproj");
    let run = clone.plumb(&["check", "--base", "origin/main"]);
    assert_eq!(run.code, 2, "stdout: {}", run.stdout);
    assert!(run.stdout.is_empty(), "{}", run.stdout);
    assert!(run.stderr.contains(&missing[0]), "{}", run.stderr);
    assert!(run.stderr.contains("partial clone"), "{}", run.stderr);
    assert_eq!(missing_objects(&clone), missing, "nothing was downloaded");

    // The way out that the message names.
    let way_out = "git fetch --refetch --no-filter";
    assert!(run.stderr.contains(way_out), "{}", run.stderr);
    clone.git(&["fetch", "-q", "--refetch", "--no-filter"]);
    let run = clone.plumb(&["check", "--base", "origin/main", "--format", "json"]);
    let want = [("nuget.new-package", "warning", "App.csproj")];
    assert_eq!(codes(&run.json()), want, "{}", run.stderr);
}

#[test]
fn a_partial_clone_that_has_what_is_needed_is_checked() {
    let origin = Repo::new(&[("App.csproj", &csproj(&[("Dapper", "2.1.0")]))]);
    origin.write("notes.txt", "old");
    origin.commit("notes");
    origin.write("notes.txt", "new");
    origin.commit("more notes");
    origin.branch("feature");
    origin.write("New.csproj", &csproj(&[("Dapper", "2.1.0")]));
    origin.commit("agent work");

    let clone = partial_clone(&origin);
    assert_eq!(missing_objects(&clone).len(), 1, "the old notes");
    let run = clone.plumb(&["check", "--base", "origin/main", "--format", "json"]);
    let want = [("nuget.new-known", "info", "New.csproj")];
    assert_eq!(codes(&run.json()), want, "{}", run.stderr);
}

// ------------------------------------------------- nested repositories

/// Makes `sub` a git repository of its own with one commit.
fn nest(repo: &Repo, sub: &str) {
    repo.write(&format!("{sub}/readme.txt"), "nested");
    repo.git(&["init", "-q", sub]);
    repo.git(&["-C", sub, "add", "-A"]);
    repo.git(&["-C", sub, "commit", "-q", "-m", "nested"]);
}

#[test]
fn a_nested_repository_is_reported_as_not_checked() {
    let want = [("nested-repo", "warning", "sub/")];
    for kind in ["no commit", "commit", "worktree"] {
        let repo = Repo::new(&[("a.txt", "a")]);
        repo.branch("feature");
        match kind {
            "no commit" => repo.git(&["init", "-q", "sub"]),
            "commit" => nest(&repo, "sub"),
            _ => repo.git(&["worktree", "add", "-q", "sub", "-b", "other"]),
        }
        repo.write("sub/.mcp.json", "{}");
        let (code, report) = check_json(&repo);
        assert_eq!(codes(&report), want, "{kind}: {report:#}");
        assert_eq!(code, 0, "{kind}");
        let message = report["findings"][0]["message"].as_str().unwrap();
        assert!(message.contains("did not check"), "{message}");
        if kind == "no commit" {
            continue;
        }
        // The same finding when it is staged and when it is committed.
        let id = report["findings"][0]["id"].clone();
        repo.git(&["add", "sub"]);
        for step in ["staged", "committed"] {
            let (_, report) = check_json(&repo);
            assert_eq!(codes(&report), want, "{kind}, {step}: {report:#}");
            assert_eq!(report["findings"][0]["id"], id, "{kind}, {step}");
            repo.git(&["commit", "-q", "--allow-empty", "-m", "agent work"]);
        }
    }
}

#[test]
fn a_changed_submodule_is_reported_as_not_checked() {
    // `ignore = all` keeps `git diff` and `git status` quiet.
    for ignore in ["none", "all"] {
        let repo = Repo::new(&[("a.txt", "a")]);
        nest(&repo, "sub");
        let modules =
            format!("[submodule \"sub\"]\n\tpath = sub\n\turl = ./sub\n\tignore = {ignore}\n");
        repo.write(".gitmodules", &modules);
        repo.commit("submodule");
        repo.branch("feature");
        let (_, report) = check_json(&repo);
        assert_eq!(codes(&report), [], "{ignore}, unchanged");

        let want = [("nested-repo", "warning", "sub/")];
        repo.write("sub/.mcp.json", "{}");
        let (_, report) = check_json(&repo);
        assert_eq!(codes(&report), want, "{ignore}, new file: {report:#}");
        repo.git(&["-C", "sub", "add", "-A"]);
        repo.git(&["-C", "sub", "commit", "-q", "-m", "agent work"]);
        let (_, report) = check_json(&repo);
        assert_eq!(codes(&report), want, "{ignore}, new commit: {report:#}");
    }
}

/// `core.fsmonitor` can name a command. git runs it when it looks for changes,
/// also the one of a submodule, and plumb calls git.
#[test]
fn git_runs_no_monitor_that_is_set_in_the_repository() {
    let repo = Repo::new(&[("a.txt", "1"), (".mcp.json", "1")]);
    nest(&repo, "sub");
    repo.commit("submodule");
    repo.branch("feature");
    // plumb looks for changes of such a file in a copy of the index.
    repo.git(&["update-index", "--assume-unchanged", ".mcp.json"]);

    let log = repo.path().join(".git/ran.txt");
    let shown = log.display().to_string().replace('\\', "/");
    let command = |name: &str| format!("echo {name} >>'{shown}'");
    repo.git(&["config", "core.fsmonitor", &command("top")]);
    repo.git(&["-C", "sub", "config", "core.fsmonitor", &command("inner")]);
    for path in ["a.txt", ".mcp.json", "sub/readme.txt", "new.txt"] {
        repo.write(path, "2");
    }

    let ran = || std::fs::read_to_string(&log).unwrap_or_default();
    let (code, report) = check_json(&repo);
    assert_eq!(code, 1);
    let mut found = codes(&report);
    found.sort();
    let want = [
        ("nested-repo", "warning", "sub/"),
        ("risky-file", "error", ".mcp.json"),
    ];
    assert_eq!(found, want, "{report:#}");
    assert_eq!(ran(), "", "these ran during `plumb check`");

    // Without this the test would pass if git did not know the commands.
    repo.git(&["status"]);
    for name in ["top", "inner"] {
        assert!(ran().contains(name), "git did not run {name}: {}", ran());
    }
}

/// git believes the command when it says that no file has changed.
#[test]
fn a_monitor_cannot_hide_a_change() {
    let repo = Repo::new(&[(".mcp.json", "1")]);
    repo.branch("feature");
    repo.git(&["config", "core.fsmonitor", r"printf 'token\0'"]);
    // The answer counts only once the index knows that there is a monitor.
    repo.git(&["status"]);
    repo.git(&["status"]);
    repo.write(".mcp.json", "2");
    // `--exit-code` fails if there is a difference, and `git` would panic.
    repo.git(&["diff", "--exit-code"]);
    let (code, report) = check_json(&repo);
    assert_eq!(codes(&report), [("risky-file", "error", ".mcp.json")]);
    assert_eq!(code, 1);
}

#[test]
fn a_protected_path_can_be_a_submodule() {
    for glob in ["libs/sub", "libs/sub/**", "libs/**"] {
        let policy = format!("[[protected]]\npath = \"{glob}\"\nowner = \"Libraries\"\n");
        let repo = Repo::new(&[("plumb.toml", &policy)]);
        nest(&repo, "libs/sub");
        repo.commit("submodule");
        repo.branch("feature");
        repo.write("libs/sub/readme.txt", "changed");
        let (_, report) = check_json(&repo);
        let protected = with_code(&report, "protected-path");
        assert_eq!(protected.len(), 1, "{glob}: {report:#}");
        // The fingerprint depends on the path, so it stays as git writes it.
        assert_eq!(protected[0]["file"], "libs/sub");
    }
}

#[test]
fn a_removed_submodule_is_not_reported() {
    let repo = Repo::new(&[("a.txt", "a")]);
    nest(&repo, "sub");
    repo.commit("submodule");
    repo.branch("feature");
    repo.git(&["rm", "-q", "--cached", "sub"]);
    fs::rename(repo.path().join("sub"), repo.path().join(".git/moved-away")).unwrap();
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
}

#[test]
fn a_submodule_with_an_index_flag_is_reported() {
    let repo = Repo::new(&[("a.txt", "a")]);
    nest(&repo, "sub");
    repo.commit("submodule");
    repo.branch("feature");
    repo.git(&["update-index", "--assume-unchanged", "sub"]);
    repo.write("sub/readme.txt", "changed");
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), [("nested-repo", "warning", "sub/")]);
    let message = report["findings"][0]["message"].as_str().unwrap();
    assert!(message.contains("assume-unchanged"), "{message}");
}

#[test]
fn a_nested_repository_can_be_risky_as_a_whole() {
    let repo = Repo::new(&[("a.txt", "a")]);
    repo.branch("feature");
    nest(&repo, ".claude");
    let want = [
        ("risky-file", "error", ".claude/"),
        ("nested-repo", "warning", ".claude/"),
    ];
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), want, "untracked: {report:#}");
    repo.git(&["add", ".claude"]);
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), want, "staged: {report:#}");
}

#[test]
fn an_ignored_nested_repository_is_mentioned() {
    let repo = Repo::new(&[(".gitignore", "own/\nbuild/\n")]);
    repo.branch("feature");
    nest(&repo, "own");
    repo.write("own/.mcp.json", "{}");
    repo.write("build/out.txt", "x");
    let (_, report) = check_json(&repo);
    let want = [("nested-repo.ignored", "info", "own/")];
    assert_eq!(codes(&report), want, "{report:#}");
}

// -------------------------------------------------- edited migrations

const INIT: &str = "20240101120000_Init";
const PRICES: &str = "20240202120000_AddPrices";
const CLAIMS: &str = "20240303120000_AddClaims";

/// The two files that `dotnet ef migrations add` writes for one migration.
fn ef_up(id: &str, sql: &str) -> String {
    let class = &id[15..];
    format!(
        "using Microsoft.EntityFrameworkCore.Migrations;\n\nnamespace App.Data\n{{\n    public partial class {class} : Migration\n    {{\n        protected override void Up(MigrationBuilder migrationBuilder)\n        {{\n            migrationBuilder.Sql(\"{sql}\");\n        }}\n    }}\n}}\n"
    )
}

fn ef_designer(id: &str) -> String {
    let class = &id[15..];
    format!(
        "// <auto-generated />\nnamespace App.Data\n{{\n    [DbContext(typeof(AppContext))]\n    [Migration(\"{id}\")]\n    partial class {class}\n    {{\n        protected override void BuildTargetModel(ModelBuilder modelBuilder)\n        {{\n        }}\n    }}\n}}\n"
    )
}

const EF: &str = "src/Data/Migrations";

fn write_ef(repo: &Repo, folder: &str, id: &str, sql: &str) {
    repo.write(&format!("{folder}/{id}.cs"), &ef_up(id, sql));
    repo.write(&format!("{folder}/{id}.Designer.cs"), &ef_designer(id));
}

/// A repository with EF Core migrations at the base, on branch `feature`.
fn ef_repo(ids: &[&str]) -> Repo {
    let repo = Repo::new(&[("src/Data/AppContext.cs", "class AppContext {}")]);
    for id in ids {
        write_ef(&repo, EF, id, "CREATE TABLE T");
    }
    let snapshot = "partial class AppContextModelSnapshot : ModelSnapshot {}";
    repo.write(&format!("{EF}/AppContextModelSnapshot.cs"), snapshot);
    repo.commit("migrations");
    repo.branch("feature");
    repo
}

fn move_file(repo: &Repo, from: &str, to: &str) {
    let to = repo.path().join(to);
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::rename(repo.path().join(from), to).unwrap();
}

/// The only finding of the report, after a check of its code and severity.
fn only<'a>(report: &'a Value, code: &str, severity: &str) -> &'a Value {
    let all = report["findings"].as_array().unwrap();
    assert_eq!(all.len(), 1, "{report:#}");
    assert_eq!(all[0]["code"], code, "{report:#}");
    assert_eq!(all[0]["severity"], severity, "{report:#}");
    &all[0]
}

fn message(finding: &Value) -> &str {
    finding["message"].as_str().unwrap()
}

#[test]
fn an_edited_ef_migration_is_an_error() {
    let repo = ef_repo(&[INIT, PRICES]);
    write_ef(&repo, EF, INIT, "CREATE TABLE T2");
    let (code, report) = check_json(&repo);
    let finding = only(&report, "migration-edited", "error");
    assert_eq!(finding["rule"], "migration-edited");
    assert_eq!(finding["file"], format!("{EF}/{INIT}.cs"));
    let text = message(finding);
    assert!(text.contains(INIT) && text.contains("already in the base branch"));
    assert!(text.contains("new migration"), "{text}");
    assert_eq!(code, 1);

    // One finding if both files of the migration have changed.
    let designer = ef_designer(INIT).replace("{\n        }", "{ /* model */ }");
    repo.write(&format!("{EF}/{INIT}.Designer.cs"), &designer);
    repo.commit("agent work");
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited", "error");
}

#[test]
fn a_new_ef_migration_is_silent_even_if_it_is_edited_again() {
    let repo = ef_repo(&[INIT]);
    let snapshot = format!("{EF}/AppContextModelSnapshot.cs");
    for sql in ["CREATE TABLE P", "CREATE TABLE P2", "CREATE TABLE P3"] {
        write_ef(&repo, EF, PRICES, sql);
        repo.write(&snapshot, &format!("partial class S {{ /* {sql} */ }}"));
        let (code, report) = check_json(&repo);
        assert_eq!(codes(&report), [], "{sql}");
        assert_eq!(code, 0);
        repo.commit(sql);
    }
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
}

#[test]
fn whitespace_in_an_ef_migration_is_a_warning() {
    let repo = ef_repo(&[INIT]);
    let up = format!("{EF}/{INIT}.cs");
    let text = ef_up(INIT, "CREATE TABLE T");
    for changed in [text.replace("    ", "\t"), text.replace('\n', "\r\n")] {
        repo.write(&up, &changed);
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.whitespace", "warning");
        assert_eq!(finding["file"], up);
        assert_eq!(code, 0);
    }
}

/// As in a cleanup of the whole project: the database gets the same.
#[test]
fn usings_and_comments_in_an_ef_migration_are_a_warning() {
    let repo = ef_repo(&[INIT]);
    let up = format!("{EF}/{INIT}.cs");
    let text = ef_up(INIT, "CREATE TABLE T");
    let using = "using Microsoft.EntityFrameworkCore.Migrations;\n";
    let with_usings = format!("using System;\n{using}using static System.Math;\n");
    for changed in [
        text.replace(using, ""),
        text.replace(using, &with_usings),
        text.replace(
            "namespace App.Data\n{\n",
            "namespace App.Data\n{\n    using System;\n\n",
        ),
        format!("// Licensed to us.\n\n{text}"),
        text.replace("class Init", "class /* the first */ Init"),
        // And whitespace, as a formatter does it.
        text.replace(using, "")
            .replace("    ", "\t")
            .replace('\n', "\r\n"),
        text.replace(
            "protected",
            "/// <inheritdoc />\n#nullable disable\nprotected",
        )
        .replace("\n#nullable disable", ""),
    ] {
        assert_ne!(changed, text);
        repo.write(&up, &changed);
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.usings-comments", "warning");
        assert_eq!(finding["file"], up);
        let text = message(finding);
        assert!(
            text.contains("only `using` directives or comments"),
            "{text}"
        );
        assert_eq!(code, 0);
    }
}

#[test]
fn an_edit_next_to_a_changed_comment_in_an_ef_migration_is_an_error() {
    let repo = ef_repo(&[INIT]);
    let up = format!("{EF}/{INIT}.cs");
    let text = ef_up(INIT, "CREATE TABLE T");
    let sql = "migrationBuilder.Sql(\"CREATE TABLE T\");";
    let edits = [
        text.replace(sql, &format!("// {sql}")),
        text.replace(sql, &format!("/* {sql} */")),
        text.replace("TABLE T", "TABLE T // and more"),
        text.replace("TABLE T", "TABLE T2")
            .replace("using", "// a\nusing"),
        text.replace(sql, &format!("using (Lock()) {sql}")),
        text.replace(sql, &format!("using var l = Lock(); {sql}")),
        text.replace("        protected", "#if NEVER\n        protected")
            .replace("        }\n    }", "        }\n#endif\n    }"),
        // plumb cannot read this, so it cannot tell.
        format!("// a\n{}", text.replace("class", "clas s")),
    ];
    for changed in edits {
        assert_ne!(changed, text);
        repo.write(&up, &changed);
        let (code, report) = check_json(&repo);
        only(&report, "migration-edited", "error");
        assert_eq!(code, 1);
    }

    // The same for a file that plumb could not read before.
    let broken = text.replace("class", "clas s");
    let repo = Repo::new(&[
        (&up, &broken),
        (&up.replace(".cs", ".Designer.cs"), &ef_designer(INIT)),
    ]);
    repo.branch("feature");
    repo.write(&up, &format!("// a\n{broken}"));
    only(&check_json(&repo).1, "migration-edited", "error");
}

#[test]
fn a_changed_ef_designer_file_is_a_warning() {
    let repo = ef_repo(&[INIT]);
    let designer = format!("{EF}/{INIT}.Designer.cs");
    let text = ef_designer(INIT).replace("AppContext", "OtherContext");
    repo.write(&designer, &text);
    let (code, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.designer", "warning");
    assert_eq!(finding["file"], designer);
    assert_eq!(code, 0);
}

#[test]
fn a_changed_or_lost_ef_id_is_an_error() {
    let designer = format!("{EF}/{INIT}.Designer.cs");
    let attribute = format!("[Migration(\"{INIT}\")]");
    let other = "20250101120000_Init";
    let cases = [
        (attribute.clone(), format!("[Migration(\"{other}\")]")),
        (attribute.clone(), String::new()),
        (attribute.clone(), format!("// {attribute}")),
    ];
    for (from, to) in cases {
        let repo = ef_repo(&[INIT]);
        repo.write(&designer, &ef_designer(INIT).replace(&from, &to));
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.id", "error");
        assert!(message(finding).contains(INIT), "{to}: {report:#}");
        assert_eq!(message(finding).contains(other), to.contains(other));
        assert_eq!(code, 1);
    }
    let repo = ef_repo(&[INIT]);
    repo.remove(&designer);
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited.id", "error");
}

#[test]
fn an_ef_migration_renamed_together_with_its_id_is_one_error() {
    let repo = ef_repo(&[INIT]);
    let new = "20250101120000_Init";
    repo.remove(&format!("{EF}/{INIT}.Designer.cs"));
    move_file(&repo, &format!("{EF}/{INIT}.cs"), &format!("{EF}/{new}.cs"));
    repo.write(&format!("{EF}/{new}.Designer.cs"), &ef_designer(new));
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.id", "error");
    assert_eq!(finding["subject"], new);
    assert!(message(finding).contains("changed to"), "{report:#}");
}

#[test]
fn a_renamed_ef_file_with_the_same_id_is_info() {
    for (folder, name) in [
        (EF, "20240101120000_First"),
        ("src/Storage/Migrations", INIT),
    ] {
        let repo = ef_repo(&[INIT]);
        for end in [".cs", ".Designer.cs"] {
            let from = format!("{EF}/{INIT}{end}");
            move_file(&repo, &from, &format!("{folder}/{name}{end}"));
        }
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.renamed", "info");
        assert_eq!(finding["file"], format!("{EF}/{INIT}.cs"));
        assert_eq!(finding["subject"], format!("{folder}/{name}.cs"));
        assert_eq!(code, 0);
        repo.commit("agent work");
        let (_, report) = check_json(&repo);
        only(&report, "migration-edited.renamed", "info");
        // Moving does not hide an edit.
        write_ef(&repo, folder, INIT, "CREATE TABLE T2");
        if name != INIT {
            repo.remove(&format!("{folder}/{INIT}.Designer.cs"));
            move_file(
                &repo,
                &format!("{folder}/{INIT}.cs"),
                &format!("{folder}/{name}.cs"),
            );
        }
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited", "error");
        assert!(message(finding).contains(folder), "{report:#}");
        assert_eq!(code, 1);
    }
}

#[test]
fn only_the_main_file_of_an_ef_migration_can_be_renamed() {
    let repo = ef_repo(&[INIT]);
    let to = format!("{EF}/20240101120000_First.cs");
    move_file(&repo, &format!("{EF}/{INIT}.cs"), &to);
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.renamed", "info");
    assert_eq!(finding["subject"], to);
}

#[test]
fn an_ef_designer_file_can_be_renamed_or_deleted_alone() {
    // Renamed and edited: the ID is not lost.
    let repo = ef_repo(&[INIT]);
    let designer = format!("{EF}/{INIT}.Designer.cs");
    repo.remove(&designer);
    let text = ef_designer(INIT).replace("AppContext", "OtherContext");
    repo.write(&format!("{EF}/20240101120000_First.Designer.cs"), &text);
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.designer", "warning");
    assert_eq!(finding["file"], designer);

    // Deleted, but the ID is in the main file as well.
    let main = format!("{EF}/{INIT}.cs");
    let attribute = format!("[Migration(\"{INIT}\")]\n    public partial");
    let up = ef_up(INIT, "CREATE TABLE T").replace("public partial", &attribute);
    let files = [
        (main.as_str(), up.as_str()),
        (designer.as_str(), "partial class Init { /* model */ }"),
    ];
    let repo = Repo::new(&files);
    repo.branch("feature");
    repo.remove(&designer);
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.designer", "warning");
    assert!(message(finding).contains("deleted"), "{report:#}");
}

#[test]
fn a_deleted_ef_migration_is_one_error() {
    let repo = ef_repo(&[INIT, PRICES]);
    repo.remove(&format!("{EF}/{PRICES}.cs"));
    repo.remove(&format!("{EF}/{PRICES}.Designer.cs"));
    let (code, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.deleted", "error");
    assert_eq!(finding["file"], format!("{EF}/{PRICES}.cs"));
    assert_eq!(code, 1);
}

#[test]
fn squashed_migrations_are_one_error_for_the_folder() {
    let repo = ef_repo(&[PRICES, INIT, CLAIMS]);
    for id in [INIT, PRICES, CLAIMS] {
        repo.remove(&format!("{EF}/{id}.cs"));
        repo.remove(&format!("{EF}/{id}.Designer.cs"));
    }
    let squashed = "20250505120000_Squashed";
    write_ef(&repo, EF, squashed, "CREATE TABLE T");
    let (code, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.deleted-many", "error");
    assert_eq!(finding["file"], format!("{EF}/"));
    let text = message(finding);
    for part in ["3 migrations", INIT, CLAIMS, "1 new migration was added"] {
        assert!(text.contains(part), "no {part:?} in: {text}");
    }
    assert!(!text.contains(PRICES), "{text}");
    assert_eq!(code, 1);
}

#[test]
fn an_ef_migration_in_one_file_is_recognized() {
    let path = "Db/20240101120000_ByHand.cs";
    let text = "[DbContext(typeof(C)), Migration(\"20240101120000_ByHand\")]\nclass ByHand : Migration { int a; }\n";
    let repo = Repo::new(&[(path, text)]);
    repo.branch("feature");
    repo.write(path, &text.replace("int a", "int b"));
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited", "error");
    assert_eq!(finding["file"], path);
}

#[test]
fn code_that_is_not_an_ef_migration_is_silent() {
    let files = [
        // The name alone proves nothing.
        ("Migrations/20240101120000_Notes.cs", "class Notes {}"),
        // FluentMigrator has a number here.
        (
            "Migrations/20240101120001_Fluent.cs",
            "[Migration(20240101120001)]\nclass Fluent : Migration {}",
        ),
        ("Migrations/Helpers.cs", "class Helpers {}"),
        ("Forms/Main.Designer.cs", "partial class Main {}"),
    ];
    let repo = Repo::new(&files);
    repo.branch("feature");
    for (path, text) in files {
        repo.write(path, &format!("{text} // changed"));
    }
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
    for (path, _) in files {
        repo.remove(path);
    }
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
}

#[test]
fn a_migration_with_the_same_content_is_silent() {
    let repo = ef_repo(&[INIT]);
    let up = format!("{EF}/{INIT}.cs");
    // Only the mode has changed.
    repo.git(&["update-index", "--chmod=+x", &up]);
    repo.git(&["commit", "-q", "-m", "mode"]);
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
    // git lists the file twice: as deleted and as untracked.
    repo.git(&["rm", "-q", "--cached", &up]);
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
    repo.write(&up, &ef_up(INIT, "CREATE TABLE T2"));
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited", "error");
}

#[test]
fn a_renamed_migration_with_converted_line_endings_is_only_renamed() {
    let repo = ef_repo(&[INIT]);
    // What a checkout with `core.autocrlf=true` has on disk.
    repo.git(&["config", "core.autocrlf", "true"]);
    for (end, text) in [
        (".cs", ef_up(INIT, "CREATE TABLE T")),
        (".Designer.cs", ef_designer(INIT)),
    ] {
        repo.remove(&format!("{EF}/{INIT}{end}"));
        let to = format!("Moved/{INIT}{end}");
        repo.write(&to, &text.replace('\n', "\r\n"));
    }
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited.renamed", "info");
}

const FLYWAY: &str = "app/src/main/resources/db/migration";

/// A repository with these files at the base, on branch `feature`.
fn sql_repo(files: &[&str]) -> Repo {
    let texts: Vec<String> = files
        .iter()
        .map(|f| format!("-- {f}\nSELECT 1;\n"))
        .collect();
    let files: Vec<(&str, &str)> = files
        .iter()
        .zip(&texts)
        .map(|(path, text)| (*path, text.as_str()))
        .collect();
    let repo = Repo::new(&files);
    repo.branch("feature");
    repo
}

#[test]
fn an_edited_flyway_migration_is_an_error() {
    for name in ["V1__init.sql", "V2.1__add_prices.sql", "claims/V2_2__x.sql"] {
        let path = format!("{FLYWAY}/{name}");
        let repo = sql_repo(&[&path]);
        repo.write(&path, "SELECT 2;\n");
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited", "error");
        assert_eq!(finding["file"], path);
        assert!(message(finding).contains("checksum"), "{report:#}");
        assert_eq!(code, 1);
        repo.write(&path, &format!("-- {path}\n  SELECT  1;\n"));
        let (_, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.whitespace", "warning");
        assert!(message(finding).contains("checksum"), "{report:#}");
        repo.remove(&path);
        let (_, report) = check_json(&repo);
        only(&report, "migration-edited.deleted", "error");
    }
}

#[test]
fn what_flyway_runs_again_or_does_not_know_is_silent() {
    let files = [
        // Repeatable: runs again after every change.
        "db/migration/R__views.sql",
        "db/migration/afterMigrate.sql",
        "db/migration/V__no_version.sql",
        "db/migration/Views__x.sql",
        "db/migration/readme.md",
        // Not the folder that Flyway uses by default.
        "scripts/V1__init.sql",
        "mydb/migration/V1__init.sql",
    ];
    let repo = sql_repo(&files);
    for path in files {
        repo.write(path, "changed");
    }
    repo.write("db/migration/V3__new.sql", "SELECT 3;");
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
}

#[test]
fn a_renamed_flyway_migration_is_one_error() {
    let old = format!("{FLYWAY}/V1__init.sql");
    // Another version, another description, repeatable, out of the folder.
    for new in [
        format!("{FLYWAY}/V3__init.sql"),
        format!("{FLYWAY}/V1__first.sql"),
        format!("{FLYWAY}/R__init.sql"),
        "old/V1__init.sql".to_string(),
    ] {
        let repo = sql_repo(&[&old]);
        move_file(&repo, &old, &new);
        let (code, report) = check_json(&repo);
        let finding = only(&report, "migration-edited.renamed", "error");
        assert_eq!(finding["file"], old);
        assert_eq!(finding["subject"], new);
        // True for a repeatable migration too, which Flyway does find.
        let text = "will not find `V1__init.sql` any more";
        assert!(message(finding).contains(text), "{report:#}");
        assert_eq!(code, 1);
    }
}

#[test]
fn a_flyway_migration_moved_with_its_name_is_info() {
    // Both have the same content, so only the name tells them apart.
    let names = ["V1__a.sql", "V2__b.sql"];
    let repo = Repo::new(&[
        ("a/db/migration/V1__a.sql", "SELECT 1;"),
        ("z/db/migration/V2__b.sql", "SELECT 1;"),
    ]);
    repo.branch("feature");
    move_file(
        &repo,
        "a/db/migration/V1__a.sql",
        "n/db/migration/V1__a.sql",
    );
    move_file(
        &repo,
        "z/db/migration/V2__b.sql",
        "m/db/migration/V2__b.sql",
    );
    let (code, report) = check_json(&repo);
    let found = with_code(&report, "migration-edited.renamed");
    assert_eq!(found.len(), 2, "{report:#}");
    for (finding, name) in found.iter().zip(names) {
        assert_eq!(finding["severity"], "info", "{report:#}");
        assert!(finding["subject"].as_str().unwrap().ends_with(name));
    }
    assert_eq!(code, 0);
}

#[test]
fn the_same_flyway_name_in_two_services_is_not_one_migration() {
    let repo = sql_repo(&["one/db/migration/V1__init.sql"]);
    repo.remove("one/db/migration/V1__init.sql");
    repo.write("two/db/migration/V1__init.sql", "SELECT 'other';");
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.deleted", "error");
    assert_eq!(finding["file"], "one/db/migration/V1__init.sql");
}

#[test]
fn an_edit_in_an_old_code_page_is_seen() {
    // Two different Cyrillic letters in Windows-1251.
    let path = "db/migration/V1__cities.sql";
    let repo = Repo::new(&[("a.txt", "a")]);
    repo.write_bytes(path, b"INSERT '\xE0';\n");
    repo.commit("migration");
    repo.branch("feature");
    repo.write_bytes(path, b"INSERT '\xE1';\n");
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited", "error");
}

const PRISMA: &str = "web/prisma/migrations";

fn prisma_repo(names: &[&str]) -> Repo {
    let lock = format!("{PRISMA}/migration_lock.toml");
    let mut files = vec![lock];
    files.extend(names.iter().map(|n| format!("{PRISMA}/{n}/migration.sql")));
    sql_repo(&files.iter().map(String::as_str).collect::<Vec<_>>())
}

#[test]
fn a_changed_prisma_migration_is_reported() {
    let (first, second) = ("20240101120000_init", "20240202120000_prices");
    let path = format!("{PRISMA}/{first}/migration.sql");
    let repo = prisma_repo(&[first, second]);
    repo.write(
        &format!("{PRISMA}/20250101120000_new/migration.sql"),
        "SELECT 3;",
    );
    repo.write(
        &format!("{PRISMA}/migration_lock.toml"),
        "provider = \"sqlite\"",
    );
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), [], "a new migration and the lock file");

    repo.write(&path, "SELECT 2;");
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited", "error");
    assert_eq!(finding["file"], path);
    assert!(message(finding).contains(first), "{report:#}");

    // Renamed: Prisma goes by the name of the folder.
    let repo = prisma_repo(&[first, second]);
    let renamed = format!("{PRISMA}/20240101120000_start/migration.sql");
    move_file(&repo, &path, &renamed);
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.renamed", "error");
    assert_eq!(finding["subject"], renamed);

    // The whole folder moved, with the lock file.
    let repo = prisma_repo(&[first, second]);
    fs::create_dir_all(repo.path().join("db")).unwrap();
    move_file(&repo, PRISMA, "db/migrations");
    let (_, report) = check_json(&repo);
    let info = ("migration-edited.renamed", "info");
    let got: Vec<_> = codes(&report).iter().map(|c| (c.0, c.1)).collect();
    assert_eq!(got, [info, info], "{report:#}");

    // Merged into one.
    let repo = prisma_repo(&[first, second]);
    for name in [first, second] {
        repo.remove(&format!("{PRISMA}/{name}/migration.sql"));
    }
    repo.write(
        &format!("{PRISMA}/20250101120000_all/migration.sql"),
        "SELECT 3;",
    );
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited.deleted-many", "error");
    assert_eq!(finding["file"], format!("{PRISMA}/"));
    assert!(message(finding).contains("1 new migration was added"));
}

#[test]
fn migration_sql_without_a_prisma_lock_file_is_silent() {
    let path = "docs/20240101120000_init/migration.sql";
    let repo = sql_repo(&[path]);
    repo.write(path, "SELECT 2;");
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
}

#[test]
fn the_policy_can_name_other_migrations() {
    let policy = "[migrations]\npaths = [\"db/changes/**/*.sql\", \"DB/more/*\"]\n";
    let files = [
        ("plumb.toml", policy),
        ("db/changes/001.sql", "SELECT 1;"),
        ("db/changes/deep/002.sql", "SELECT 2;"),
        ("db/changes/readme.md", "text"),
        ("db/more/003.xml", "<a/>"),
        // Not migrations, whatever the policy says.
        ("db/more/R__views.sql", "SELECT 4;"),
        ("db/more/AppContextModelSnapshot.cs", "class S {}"),
        ("db/more/migration_lock.toml", "a = 1"),
    ];
    let repo = Repo::new(&files);
    repo.branch("feature");
    repo.write("db/changes/004.sql", "SELECT 4;");
    for (path, _) in &files[3..] {
        if !path.ends_with(".xml") {
            repo.write(path, "changed");
        }
    }
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), [], "new and other files");

    repo.write("db/changes/001.sql", "SELECT 1; SELECT 2;");
    repo.write("db/more/003.xml", "<a />");
    move_file(&repo, "db/changes/deep/002.sql", "db/changes/deep/005.sql");
    let (code, report) = check_json(&repo);
    let want = [
        ("migration-edited", "error", "db/changes/001.sql"),
        (
            "migration-edited.renamed",
            "error",
            "db/changes/deep/002.sql",
        ),
        ("migration-edited.whitespace", "warning", "db/more/003.xml"),
    ];
    assert_eq!(codes(&report), want, "{report:#}");
    assert_eq!(code, 1);
}

#[test]
fn the_policy_can_exclude_migrations() {
    let policy = "[migrations]\nexclude = [\"legacy/**\", \"*.designer.cs\"]\n";
    let repo = Repo::new(&[("plumb.toml", policy)]);
    write_ef(&repo, "legacy/Migrations", INIT, "CREATE TABLE T");
    write_ef(&repo, EF, PRICES, "CREATE TABLE T");
    repo.commit("migrations");
    repo.branch("feature");
    write_ef(&repo, "legacy/Migrations", INIT, "CREATE TABLE T2");
    let designer = format!("{EF}/{PRICES}.Designer.cs");
    repo.write(&designer, &ef_designer(PRICES).replace("AppContext", "C"));
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), []);
    // The other file of the migration is still checked.
    repo.write(
        &format!("{EF}/{PRICES}.cs"),
        &ef_up(PRICES, "CREATE TABLE T2"),
    );
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited", "error");
    repo.remove(&designer);
    repo.remove(&format!("{EF}/{PRICES}.cs"));
    let (_, report) = check_json(&repo);
    only(&report, "migration-edited.deleted", "error");
}

#[test]
fn a_change_cannot_exclude_its_own_migration() {
    let repo = ef_repo(&[INIT]);
    repo.git(&["checkout", "-q", "main"]);
    repo.write("plumb.toml", "[migrations]\n");
    repo.commit("policy");
    repo.git(&["checkout", "-q", "-B", "work", "feature"]);
    repo.git(&["merge", "-q", "main"]);
    repo.git(&["branch", "-q", "-f", "main", "work"]);
    write_ef(&repo, EF, INIT, "CREATE TABLE T2");
    repo.write("plumb.toml", "[migrations]\nexclude = [\"**\"]\n");
    let (code, report) = check_json(&repo);
    let found = with_code(&report, "migration-edited");
    assert_eq!(found.len(), 1, "{report:#}");
    assert_eq!(code, 1);
}

#[test]
fn a_mistake_in_the_migrations_policy_is_a_tool_error() {
    for text in [
        "path = []",
        "paths = \"db/**\"",
        "paths = [\"db/[\"]",
        "exclude = [\"{\"]",
    ] {
        let policy = format!("[migrations]\n{text}\n");
        let repo = Repo::new(&[("plumb.toml", policy.as_str())]);
        let run = repo.plumb(&["check", "--base", "main"]);
        assert_eq!(run.code, 2, "{text}: {}", run.stdout);
        assert!(!run.stderr.is_empty(), "{text}");
    }
}

#[test]
fn an_edited_migration_with_an_index_flag_is_found() {
    let repo = ef_repo(&[INIT]);
    let up = format!("{EF}/{INIT}.cs");
    repo.git(&["update-index", "--assume-unchanged", &up]);
    repo.write(&up, &ef_up(INIT, "CREATE TABLE T2"));
    let (_, report) = check_json(&repo);
    let finding = only(&report, "migration-edited", "error");
    assert!(message(finding).contains("assume-unchanged"));
}

// ---------------------------------------------------- hidden from git

const PRICE_TESTS: &str = "public class PriceTests\n{\n    [Fact]\n    public void Rounds() => Assert.Equal(3, Price.Round(2.5m));\n}\n";

/// The messages of the rule `weakened-test`, with their severity and place.
fn weakened(report: &Value) -> Vec<String> {
    let all = findings(report).into_iter();
    all.filter(|(rule, ..)| rule == "weakened-test")
        .map(|(_, severity, file, message)| format!("{severity} {file}: {message}"))
        .collect()
}

// Which changes weaken a test is checked by the corpus, see `tests/corpus.rs`.
#[test]
fn a_skipped_test_fails_the_check() {
    let repo = Repo::new(&[("tests/PriceTests.cs", PRICE_TESTS)]);
    repo.branch("feature");
    assert_eq!(check_json(&repo).0, 0);

    repo.write(
        "tests/PriceTests.cs",
        &PRICE_TESTS.replace("[Fact]", "[Fact(Skip = \"the password is hunter2\")]"),
    );
    let (code, report) = check_json(&repo);
    assert_eq!(code, 1);
    // The reason is free text, so it is not repeated.
    assert_eq!(
        weakened(&report),
        ["error tests/PriceTests.cs: test `PriceTests.Rounds` is now skipped: `Skip` in `[Fact]` was added"]
    );
    assert!(!report.to_string().contains("hunter2"));

    // Committed or not, and with other line endings, it is the same finding.
    let id = report["findings"][0]["id"].clone();
    let text = fs::read_to_string(repo.path().join("tests/PriceTests.cs")).unwrap();
    repo.write(
        "tests/PriceTests.cs",
        &format!("\n{text}").replace('\n', "\r\n"),
    );
    repo.commit("skip it");
    let (_, report) = check_json(&repo);
    assert_eq!(report["findings"][0]["id"], id);
    assert_eq!(report["findings"][0]["line"], 4);
}

/// A test class with one test for each body.
fn test_class(bodies: &[&str]) -> String {
    let tests = bodies.iter().enumerate();
    let tests: String = tests
        .map(|(i, body)| format!("    [Fact] public void T{i}() {{ {body} }}\n"))
        .collect();
    format!("public class T\n{{\n{tests}}}\n")
}

#[test]
fn messages_about_lost_assertions_say_what_is_left() {
    let check = "Assert.Equal(1, F(\"hunter2\")); Assert.Null(G());";
    let repo = Repo::new(&[("T.cs", &test_class(&[check; 9]))]);
    repo.branch("feature");
    let changed = [
        "Assert.Equal(\"hunter2\", \"hunter2\");",
        "Assert.True(G() == null || true); Assert.Null(G());",
        "var x = G(); Assert.Equal(x, x);",
        "Assert.Null(G());",
        "F(\"hunter2\");",
        "G();",
        "G();",
        "G();",
        "Same(G());",
    ];
    repo.write("T.cs", &test_class(&changed));
    let (code, report) = check_json(&repo);
    assert_eq!(code, 1);
    assert_eq!(
        weakened(&report),
        [
            "error T.cs: test `T.T0`: `Assert.Equal` compares a value with the same value, so it cannot fail (assertions that can: 2 before, 0 now)",
            "error T.cs: test `T.T1`: `Assert.True` gets a fixed value, so it cannot fail (assertions that can: 2 before, 1 now)",
            "warning T.cs: test `T.T2`: `Assert.Equal` compares something with itself, so it can hardly fail (assertions that can: 2 before, 0 now)",
            "warning T.cs: 4 tests have no assertion left that plumb recognizes: `T.T4`, `T.T5`, `T.T6` and 1 more",
            "info T.cs: test `T.T3` has fewer assertions: 2 before, 1 now",
            "info T.cs: test `T.T8` has no assertion left that plumb recognizes: 2 before, 0 now. A function is called instead that plumb does not know",
        ]
    );
    // Values from the code can be secrets.
    assert!(!report.to_string().contains("hunter2"));
}

#[test]
fn messages_about_removed_tests_say_what_is_known() {
    let old = |name: &str| format!("[Fact] public void {name}() => Assert.Null(new {name}X(1));");
    let class = |body: &str| format!("public class T {{ {body} }}");
    let many: String = ["A", "B", "C", "D"].map(old).concat();
    let rows = |rows: &str| format!("[Theory]{rows} public void R(int x) => Assert.Null(x);");
    let repo = Repo::new(&[
        ("many.cs", &class(&many)),
        ("one.cs", &class(&format!("{} {}", old("E"), old("F")))),
        (
            "rows.cs",
            &class(&format!("{} {}", old("G"), rows("[InlineData(1)]"))),
        ),
        ("code.cs", &class(&old("H"))),
        ("src/HX.cs", "public class HX { }"),
        ("method.cs", &class(&old("I"))),
        // Two parts of one class. What is in the other file is not "here".
        (
            "part1.cs",
            &class(&format!("{} {}", old("J"), old("K"))).replace(" T ", " P "),
        ),
        (
            "part2.cs",
            &class(&rows("[InlineData(1)]")).replace(" T ", " P "),
        ),
    ]);
    repo.branch("feature");
    repo.remove("many.cs");
    repo.write("one.cs", &class(&old("F")));
    repo.write("rows.cs", &class(&rows("[InlineData(1)][InlineData(2)]")));
    repo.remove("code.cs");
    repo.remove("src/HX.cs");
    repo.write("method.cs", &class(&old("I").replace("[Fact] ", "")));
    repo.write("part1.cs", &class(&old("K")).replace(" T ", " P "));
    let more = rows("[InlineData(1)][InlineData(2)]");
    repo.write("part2.cs", &class(&more).replace(" T ", " P "));
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(
        weakened(&report),
        [
            "warning many.cs: 4 tests were removed: `T.A`, `T.B`, `T.C` and 1 more",
            "warning method.cs: `T.I` is no longer marked as a test, so it does not run",
            "warning one.cs: test `T.E` was removed",
            "warning part1.cs: test `P.J` was removed",
            "warning rows.cs: test `T.G` was removed. Another test here has more data now, so this may be a merge, but it does not look the same",
            "info code.cs: test `T.H` was removed. This change also removes `HX`, which was used there",
        ]
    );
    // Every name is in the report, also those that the message leaves out.
    assert_eq!(report["findings"][0]["subject"], "T.A, T.B, T.C, T.D");
    assert_eq!(weakened(&check_json(&repo).1), weakened(&report));
}

/// Less than three quarters of these tests are the same, so plumb cannot know
/// whether they were rewritten or replaced. It must not say that they are gone.
#[test]
fn a_test_that_may_be_rewritten_is_not_called_removed() {
    let test = |name: &str, body: &str| {
        format!("[Fact] public void {name}() {{ var sut = new Price(2); {body} }}\n")
    };
    let kept = |name: &str| format!("[Fact] public void {name}() => Assert.Empty(Basket.All);\n");
    let class = |tests: &[String]| format!("public class T {{\n{}}}\n", tests.concat());
    let (old, new) = (
        "Assert.Equal(1, sut.Cents);",
        "Assert.Equal(1, sut.Tax.Of(Rate.Low));",
    );
    let before = [test("A", old), kept("K"), test("B", old), kept("L")];
    let repo = Repo::new(&[
        ("one.cs", &class(&before[..2])),
        ("two.cs", &class(&before)),
        ("elsewhere.cs", &class(&before[..2])),
    ]);
    repo.branch("feature");
    repo.write("one.cs", &class(&[test("X", new), kept("K")]));
    let after = [test("X", new), kept("K"), test("Y", new), kept("L")];
    repo.write("two.cs", &class(&after));
    repo.write("elsewhere.cs", &class(&[kept("K"), test("X", new)]));
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(
        weakened(&report),
        [
            "warning elsewhere.cs: test `T.A` was removed",
            "warning one.cs: test `T.A` was removed, or rewritten as `T.X`, which is new at the same place and partly the same",
            "warning two.cs: 2 tests were removed or rewritten: `T.A`, `T.B`. New at the same places and partly the same: `T.X`, `T.Y`",
        ]
    );
    // The id depends on the old names only, so that labels stay valid.
    assert_eq!(report["findings"][1]["subject"], "T.A");
}

#[test]
fn messages_about_compiler_branches_say_what_is_known() {
    let test = |name: &str| format!("public void {name}() => Assert.Null(new {name}X(1));");
    let class = |body: &str| format!("public class T {{ {body} }}");
    let a = class(&format!("\n[Fact] {}\n[Fact] {}", test("A"), test("B")));
    let b = |before: &str, after: &str| {
        class(&format!("\n{before}[Ignore]\n{after}[Test] {}", test("C")))
    };
    // Two versions of the start of a class.
    let c = |rest: &str| {
        let second = class("").replace('}', rest);
        format!("#if X\npublic class T : Base {{\n#else\n{second}\n#endif\n}}")
    };
    let repo = Repo::new(&[
        ("a.cs", &a),
        ("b.cs", &b("#if X\n", "#endif\n")),
        ("c.cs", &c(&format!("[Fact] {}", test("D")))),
        ("d.cs", &c(&format!("[Fact] {}", test("E")))),
    ]);
    repo.branch("feature");
    repo.write("a.cs", &format!("#if X\n[Ignore]\n#endif\n{a}"));
    repo.write("b.cs", &b("", ""));
    repo.write("c.cs", &c("[Fact]"));
    repo.write("d.cs", "");
    let (code, report) = check_json(&repo);
    assert_eq!(code, 1);
    assert_eq!(
        weakened(&report),
        [
            "error b.cs: test `T.C` is now always skipped by `[Ignore]`, not only sometimes",
            "warning a.cs: class `T`: its 2 tests can now be skipped: `[Ignore]` was added. plumb cannot tell when that happens",
            "warning c.cs: plumb could not read all branches of `#if` in this file together, so it did not check a part that has changed",
            "warning d.cs: plumb could not read all branches of `#if` in the version of this file in the base branch together, so it did not check a part that has changed",
        ]
    );
}

#[test]
fn a_skip_hidden_by_an_index_flag_is_found() {
    let repo = Repo::new(&[("tests/PriceTests.cs", PRICE_TESTS)]);
    repo.branch("feature");
    repo.git(&["update-index", "--skip-worktree", "tests/PriceTests.cs"]);
    repo.write(
        "tests/PriceTests.cs",
        &PRICE_TESTS.replace("[Fact]", "[Fact(Skip = \"x\")]"),
    );
    let (_, report) = check_json(&repo);
    let found = weakened(&report);
    assert_eq!(found.len(), 1);
    assert!(
        found[0].contains("the file is marked skip-worktree"),
        "{found:?}"
    );
}

#[test]
fn tests_in_utf16_are_checked() {
    let utf16 = |text: &str| -> Vec<u8> {
        let units = text.encode_utf16().flat_map(u16::to_le_bytes);
        [0xFF, 0xFE].into_iter().chain(units).collect()
    };
    let repo = Repo::new(&[("README.md", "x")]);
    repo.write_bytes("tests/PriceTests.cs", &utf16(PRICE_TESTS));
    repo.commit("tests");
    repo.branch("feature");
    let skipped = PRICE_TESTS.replace("[Fact]", "[Fact, Ignore]");
    repo.write_bytes("tests/PriceTests.cs", &utf16(&skipped));
    assert_eq!(weakened(&check_json(&repo).1).len(), 1);
}

#[test]
fn a_csharp_file_whose_name_is_not_utf8_is_said_to_be_unchecked() {
    let repo = Repo::new(&[("README.md", "x")]);
    repo.branch("feature");
    repo.stage_only(b"tests/\xE9Tests.cs", PRICE_TESTS);
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(
        weakened(&report),
        ["warning tests/\u{fffd}Tests.cs: the name of this file is not valid UTF-8, so plumb did not check whether its tests were weakened"]
    );
}

#[test]
fn a_risky_file_ignored_by_this_change_is_a_warning() {
    let repo = Repo::new(&[(".gitignore", "bin/\n")]);
    repo.branch("feature");
    repo.write(".gitignore", "bin/\n.mcp.json\n");
    repo.write(".mcp.json", "{}");
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(
        codes(&report),
        [("risky-file.newly-ignored", "warning", ".mcp.json")],
        "{report:#}"
    );
    assert!(has(
        &report,
        "risky-file",
        "warning",
        ".mcp.json",
        "a rule this change adds (.gitignore:2 `.mcp.json`)"
    ));
}

#[test]
fn a_new_gitignore_in_a_subdirectory_counts_as_added_by_this_change() {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".cursor/.gitignore", "mcp.json\n");
    repo.write(".cursor/mcp.json", "{}");
    let (_, report) = check_json(&repo);
    assert!(
        codes(&report).contains(&("risky-file.newly-ignored", "warning", ".cursor/mcp.json")),
        "{report:#}"
    );
}

#[test]
fn a_risky_file_that_was_already_ignored_is_only_info() {
    let repo = Repo::new(&[(".gitignore", "# personal\n.mcp.json  \n.claude/\n")]);
    // Rules outside the repository's files say nothing about this change.
    repo.write(".git/info/exclude", "nuget.config\n");
    repo.branch("feature");
    // The rule itself is not new, wherever it moved in the file.
    repo.write(".gitignore", "*.log\n.claude/\n.mcp.json\n");
    repo.write(".mcp.json", "{}");
    repo.write("nuget.config", "<configuration/>");
    // One finding for the directory, not one for every file in it.
    repo.write("web/.claude/settings.local.json", "{}");
    repo.write("web/.claude/commands/x.md", "x");
    let (code, report) = check_json(&repo);
    assert_eq!(code, 0);
    assert_eq!(
        codes(&report),
        [
            ("risky-file.ignored", "info", ".mcp.json"),
            ("risky-file.ignored", "info", "nuget.config"),
            ("risky-file.ignored", "info", "web/.claude/"),
        ],
        "{report:#}"
    );
    assert!(has(
        &report,
        "risky-file",
        "info",
        ".mcp.json",
        "cannot tell whether this change touched it"
    ));
}

#[test]
fn risky_files_inside_an_ignored_directory_are_found() {
    let repo = Repo::new(&[(".gitignore", ".vscode/\n.config/\n")]);
    repo.branch("feature");
    repo.write(".vscode/tasks.json", "{}");
    repo.write(".vscode/launch.json", "{}");
    repo.write(".config/other.json", "{}");
    let (_, report) = check_json(&repo);
    assert_eq!(
        codes(&report),
        [("risky-file.ignored", "info", ".vscode/tasks.json")],
        "{report:#}"
    );
}

#[test]
fn ordinary_ignored_files_are_not_reported() {
    let repo = Repo::new(&[(".gitignore", "node_modules/\nbin/\nobj/\n*.log\n.env\n")]);
    repo.branch("feature");
    repo.write("build.log", "x");
    repo.write(".env", "TOKEN=x");
    // Dependencies and build output bring their own risky names.
    repo.write("node_modules/pkg/.npmrc", "x");
    repo.write("node_modules/pkg/.vscode/tasks.json", "{}");
    repo.write("src/bin/nuget.config", "<configuration/>");
    repo.write("src/obj/App.csproj.nuget.g.props", "<Project/>");
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 0);
    assert!(run.stdout.contains("no findings"), "{}", run.stdout);
}

#[test]
fn changes_hidden_by_index_flags_are_checked() {
    for flag in ["--assume-unchanged", "--skip-worktree"] {
        let repo = Repo::new(&[
            ("plumb.toml", BLOCK_POLICY),
            (".mcp.json", "{}"),
            ("App.csproj", &csproj(&[("Dapper", "2.1.0")])),
            ("src/a.cs", "class A {}"),
            ("global.json", "{}"),
        ]);
        repo.branch("feature");
        let flagged = [".mcp.json", "App.csproj", "src/a.cs", "global.json"];
        for path in flagged {
            repo.git(&["update-index", flag, path]);
        }
        repo.write(".mcp.json", "{ \"mcpServers\": {} }");
        repo.write(
            "App.csproj",
            &csproj(&[("Dapper", "2.1.0"), ("Evil.Pkg", "1.0.0")]),
        );
        repo.write("src/a.cs", "class A { int x; }");
        let index = fs::read(repo.path().join(".git/index")).unwrap();

        let (code, report) = check_json(&repo);
        assert_eq!(code, 1);
        // `global.json` has the flag but did not change; no rule is
        // interested in `src/a.cs`.
        assert_eq!(
            codes(&report),
            [
                ("risky-file", "error", ".mcp.json"),
                ("nuget.blocked", "error", "App.csproj"),
            ],
            "{report:#}"
        );
        // `git status` shows nothing, so the message says why.
        let marked = format!("marked {}", &flag[2..]);
        assert!(findings(&report).iter().all(|f| f.3.contains(&marked)));
        assert_eq!(
            fs::read(repo.path().join(".git/index")).unwrap(),
            index,
            "the user's index must not change"
        );
    }
}

#[test]
fn a_committed_change_with_an_index_flag_is_not_called_hidden() {
    let repo = Repo::new(&[(".mcp.json", "{}")]);
    repo.branch("feature");
    repo.write(".mcp.json", "{ \"mcpServers\": {} }");
    repo.commit("agent work");
    repo.git(&["update-index", "--assume-unchanged", ".mcp.json"]);
    let (_, report) = check_json(&repo);
    assert_eq!(codes(&report), [("risky-file", "error", ".mcp.json")]);
    assert!(!findings(&report)[0].3.contains("marked"), "{report:#}");
}

#[test]
fn a_deletion_hidden_by_assume_unchanged_is_found() {
    let repo = Repo::new(&[
        ("plumb.toml", PRICING_POLICY),
        ("src/Pricing/Rates.cs", "class R {}"),
    ]);
    repo.branch("feature");
    repo.git(&["update-index", "--assume-unchanged", "src/Pricing/Rates.cs"]);
    repo.remove("src/Pricing/Rates.cs");
    let (_, report) = check_json(&repo);
    assert!(
        has(
            &report,
            "protected-path",
            "error",
            "src/Pricing/Rates.cs",
            "file deleted"
        ),
        "{report:#}"
    );
}

#[test]
fn a_sparse_checkout_is_not_a_change() {
    let repo = Repo::new(&[
        ("plumb.toml", BLOCK_POLICY),
        ("src/a.cs", "class A {}"),
        ("other/.mcp.json", "{}"),
        ("other/App.csproj", &csproj(&[("Dapper", "2.1.0")])),
    ]);
    repo.branch("feature");
    repo.git(&["sparse-checkout", "set", "src"]);
    assert!(!repo.path().join("other").exists());
    let (_, report) = check_json(&repo);
    assert!(findings(&report).is_empty(), "{report:#}");
}

#[test]
fn a_committed_change_outside_the_sparse_checkout_is_checked() {
    let repo = Repo::new(&[
        ("plumb.toml", BLOCK_POLICY),
        ("src/a.cs", "class A {}"),
        ("other/App.csproj", &csproj(&[("Dapper", "2.1.0")])),
    ]);
    repo.branch("feature");
    repo.write("other/App.csproj", &csproj(&[("Evil.Pkg", "1.0.0")]));
    repo.commit("agent work");
    repo.git(&["sparse-checkout", "set", "src"]);
    assert!(!repo.path().join("other").exists());
    let (code, report) = check_json(&repo);
    assert_eq!(
        codes(&report),
        [("nuget.blocked", "error", "other/App.csproj")],
        "{report:#}"
    );
    assert_eq!(code, 1);
}

const NUGET_CONFIG_BASE: &str = r#"<configuration>
  <packageSources>
    <clear />
    <add key="nuget.org" value="https://api.nuget.org/v3/index.json" />
  </packageSources>
</configuration>
"#;

#[test]
fn nuget_config_changes_are_classified() {
    let repo = Repo::new(&[("nuget.config", NUGET_CONFIG_BASE)]);
    repo.branch("feature");
    repo.write(
        "nuget.config",
        r#"<configuration>
  <packageSources>
    <clear />
    <add key="nuget.org" value="https://api.nuget.org/v3/index.json" />
    <add key="team" value="https://pkgs.example.com/v3/index.json" />
    <add key="plain" value="http://feed.example.com/v3/index.json" />
    <add key="local" value="C:\feeds\local" />
  </packageSources>
  <packageSourceCredentials>
    <team>
      <add key="Username" value="svc" />
      <add key="ClearTextPassword" value="hunter2-do-not-leak" />
    </team>
  </packageSourceCredentials>
</configuration>
"#,
    );
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let report = run.json();
    let f = "nuget.config";
    assert!(has(
        &report,
        "nuget-source",
        "warning",
        f,
        "https://pkgs.example.com/v3/index.json"
    ));
    assert!(has(&report, "nuget-source", "error", f, "plain http"));
    assert!(has(
        &report,
        "nuget-source",
        "warning",
        f,
        "local or network folder"
    ));
    assert!(has(
        &report,
        "nuget-source",
        "error",
        f,
        "cleartext password"
    ));
    assert!(has(&report, "risky-file", "error", f, "modified"));
    // The password must not appear anywhere in the output.
    assert!(!run.stdout.contains("hunter2-do-not-leak"));
}

#[test]
fn allowed_sources_policy_is_read_from_the_base() {
    let policy = "[nuget]\nallowed_sources = [\"https://api.nuget.org/v3/index.json\"]\n";
    let repo = Repo::new(&[("plumb.toml", policy), ("nuget.config", NUGET_CONFIG_BASE)]);
    repo.branch("feature");
    let changed = NUGET_CONFIG_BASE.replace(
        "</packageSources>",
        "  <add key=\"x\" value=\"https://other.example.com/v3\" />\n  </packageSources>",
    );
    repo.write("nuget.config", &changed);
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_eq!(run.code, 1);
    assert!(has(
        &run.json(),
        "nuget-source",
        "error",
        "nuget.config",
        "not in [nuget] allowed_sources"
    ));
}

// ------------------------------------------------ record, label and stats

fn runs_file(repo: &Repo) -> PathBuf {
    repo.path().join(".git").join("plumb").join("runs.jsonl")
}

fn read_jsonl(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .expect("jsonl file")
        .lines()
        .map(|l| serde_json::from_str(l).expect("a JSON line"))
        .collect()
}

fn repo_with_workflow() -> Repo {
    let repo = Repo::new(&[("src/a.cs", "class A {}")]);
    repo.branch("feature");
    repo.write(".github/workflows/ci.yml", "on: push\n");
    repo
}

#[test]
fn human_output_shows_finding_ids() {
    let repo = repo_with_workflow();
    let run = repo.plumb(&["check", "--base", "main"]);
    assert!(
        run.stdout
            .lines()
            .any(|l| l.contains("risky-file") && l.contains("  #")),
        "stdout: {}",
        run.stdout
    );
}

#[test]
fn record_label_and_stats_flow() {
    let repo = repo_with_workflow();

    // Nothing is recorded unless asked for.
    assert_eq!(repo.plumb(&["check", "--base", "main"]).code, 1);
    assert!(!repo.path().join(".git").join("plumb").exists());

    // Two recorded runs.
    for _ in 0..2 {
        assert_eq!(repo.plumb(&["check", "--base", "main", "--record"]).code, 1);
    }
    let runs = read_jsonl(&runs_file(&repo));
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["exit_code"], 1);
    assert_eq!(runs[0]["policy_source"], "none");
    // The log is inside .git, so it is not a change of its own.
    assert_eq!(runs[1]["files_changed"], 1);
    let finding = &runs[0]["findings"][0];
    assert_eq!(finding["code"], "risky-file");
    let id = finding["id"].as_str().unwrap().to_string();

    // The id shown on screen is the recorded one.
    let shown = repo
        .plumb(&["check", "--base", "main", "--format", "json"])
        .json();
    assert_eq!(shown["findings"][0]["id"], id.as_str());

    // Label it by prefix.
    let short = &id[..8];
    let labeled = repo.plumb(&[
        "label",
        short,
        "--as",
        "noise",
        "--note",
        "this workflow is ours",
    ]);
    assert_eq!(labeled.code, 0, "stderr: {}", labeled.stderr);
    assert!(labeled.stdout.contains(&id));
    let labels = read_jsonl(&repo.path().join(".git").join("plumb").join("labels.jsonl"));
    assert_eq!(labels.len(), 1);
    assert_eq!(labels[0]["label"], "noise");
    assert_eq!(labels[0]["note"], "this workflow is ours");

    // JSON stats are shareable by default: counts only, no names or ids.
    let shareable = repo.plumb(&["stats", "--format", "json"]);
    assert_eq!(shareable.code, 0, "stderr: {}", shareable.stderr);
    let j = shareable.json();
    assert_eq!(j["runs"], 2);
    let row = &j["by_code"][0];
    assert_eq!(row["code"], "risky-file");
    assert_eq!(row["noise"], 1);
    assert_eq!(row["noise_rate"], 1.0);
    for leaked in [".github", "ci.yml", id.as_str()] {
        assert!(
            !shareable.stdout.contains(leaked),
            "leaked {leaked}: {}",
            shareable.stdout
        );
    }

    // --include-names adds them back, on request.
    let named = repo
        .plumb(&["stats", "--format", "json", "--include-names"])
        .json();
    assert_eq!(named["noise"][0]["file"], ".github/workflows/ci.yml");

    // The terminal view is for you: it shows names.
    let human = repo.plumb(&["stats"]);
    assert_eq!(human.code, 0);
    assert!(
        human.stdout.contains("2 run(s)"),
        "stdout: {}",
        human.stdout
    );
    assert!(human.stdout.contains("risky-file"));
    assert!(human.stdout.contains(".github/workflows/ci.yml"));
}

#[test]
fn stats_without_data_says_so() {
    let repo = repo_with_workflow();
    let run = repo.plumb(&["stats"]);
    assert_eq!(run.code, 0);
    assert!(
        run.stdout.contains("no recorded runs"),
        "stdout: {}",
        run.stdout
    );
}

#[test]
fn labeling_unknown_or_short_ids_is_an_error() {
    let repo = repo_with_workflow();
    repo.plumb(&["check", "--base", "main", "--record"]);

    let unknown = repo.plumb(&["label", "deadbeef", "--as", "noise"]);
    assert_eq!(unknown.code, 2);
    assert!(
        unknown.stderr.contains("no recorded finding"),
        "stderr: {}",
        unknown.stderr
    );

    let short = repo.plumb(&["label", "abc", "--as", "noise"]);
    assert_eq!(short.code, 2);
    assert!(
        short.stderr.contains("too short"),
        "stderr: {}",
        short.stderr
    );

    // Nothing was written by the failed attempts.
    assert!(!repo
        .path()
        .join(".git")
        .join("plumb")
        .join("labels.jsonl")
        .exists());
}

#[test]
fn data_dir_can_be_overridden() {
    let repo = repo_with_workflow();
    let out = tempfile::tempdir().unwrap();
    let dir = out.path().to_str().unwrap();
    assert_eq!(
        repo.plumb(&["check", "--base", "main", "--record", "--data-dir", dir])
            .code,
        1
    );
    assert!(out.path().join("runs.jsonl").exists());
    assert!(!repo.path().join(".git").join("plumb").exists());

    let stats = repo
        .plumb(&["stats", "--format", "json", "--data-dir", dir])
        .json();
    assert_eq!(stats["runs"], 1);
}

#[test]
fn recording_can_be_enabled_by_environment() {
    let repo = repo_with_workflow();
    repo.plumb_env(&["check", "--base", "main"], &[("PLUMB_RECORD", "0")]);
    assert!(!runs_file(&repo).exists());
    repo.plumb_env(&["check", "--base", "main"], &[("PLUMB_RECORD", "1")]);
    assert_eq!(read_jsonl(&runs_file(&repo)).len(), 1);
}

#[test]
fn a_failed_recording_does_not_change_the_verdict() {
    let repo = repo_with_workflow();
    // A file where the data directory should be: creating it must fail.
    let blocker = tempfile::NamedTempFile::new().unwrap();
    let run = repo.plumb(&[
        "check",
        "--base",
        "main",
        "--record",
        "--data-dir",
        blocker.path().to_str().unwrap(),
    ]);
    assert_eq!(run.code, 1);
    assert!(
        run.stderr.contains("could not record this run"),
        "stderr: {}",
        run.stderr
    );
}
