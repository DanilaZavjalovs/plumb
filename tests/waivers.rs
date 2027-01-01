//! End-to-end tests of the policy file as a part of the change: `[[waiver]]`
//! entries and a plumb.toml that does not work.

mod common;

use common::{Repo, Run};
use serde_json::Value;

const WORKFLOW: &str = ".github/workflows/ci.yml";

/// `.github/workflows/ci.yml` changes in this repository, which is an error.
fn repo(policy: &str) -> Repo {
    let repo = Repo::new(&[("plumb.toml", policy), (WORKFLOW, "on: push\n")]);
    repo.branch("feature");
    repo.write(WORKFLOW, "on: pull_request\n");
    repo
}

fn waiver(what: &str, until: &str) -> String {
    format!(
        "[[waiver]]\n{what}\nreason = \"Waits for #12\"\nowner = \"Jane Doe\"\nuntil = {until}\n"
    )
}

fn for_workflows(until: &str) -> String {
    waiver(
        "rule = \"risky-file\"\npath = \".github/workflows/**\"",
        until,
    )
}

fn check(repo: &Repo) -> (i32, Value) {
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_ne!(run.code, 2, "stderr: {}", run.stderr);
    (run.code, run.json())
}

fn human(repo: &Repo) -> Run {
    repo.plumb(&["check", "--base", "main"])
}

fn all<'a>(report: &'a Value, code: &str) -> Vec<&'a Value> {
    let all = report["findings"].as_array().expect("findings array");
    all.iter().filter(|f| f["code"] == code).collect()
}

fn one<'a>(report: &'a Value, code: &str) -> &'a Value {
    let found = all(report, code);
    assert_eq!(found.len(), 1, "{code}: {report:#}");
    found[0]
}

fn message(finding: &Value) -> &str {
    finding["message"].as_str().expect("message")
}

// --------------------------------------------------------------- in force

#[test]
fn a_waived_finding_is_shown_but_does_not_fail_the_run() {
    let repo = repo(&for_workflows("2999-12-31"));
    let (code, report) = check(&repo);
    assert_eq!(code, 0);
    let finding = one(&report, "risky-file");
    assert_eq!(finding["severity"], "error");
    assert_eq!(finding["waiver"]["owner"], "Jane Doe");
    assert_eq!(finding["waiver"]["reason"], "Waits for #12");
    assert_eq!(finding["waiver"]["until"], "2999-12-31");
    assert_eq!(report["summary"]["errors"], 0);
    assert_eq!(report["summary"]["waived"], 1);

    let run = human(&repo);
    assert_eq!(run.code, 0);
    assert!(run
        .stdout
        .contains("waived by Jane Doe until 2999-12-31: Waits for #12"));
    assert!(run
        .stdout
        .contains("0 error(s), 0 warning(s), 0 info, 1 waived"));
}

#[test]
fn a_finding_without_a_waiver_says_so_and_still_fails() {
    let repo = repo("");
    let (code, report) = check(&repo);
    assert_eq!(code, 1);
    assert_eq!(one(&report, "risky-file")["waiver"], Value::Null);
    assert_eq!(report["summary"]["waived"], 0);
    assert!(!human(&repo).stdout.contains("waived"));
}

#[test]
fn a_waiver_covers_only_its_rule_and_path() {
    let policy = [
        waiver(
            "rule = \"risky-file\"\npath = \".github/workflows/release.yml\"",
            "2999-12-31",
        ),
        waiver("rule = \"protected-path\"\npath = \"**\"", "2999-12-31"),
    ];
    let (code, report) = check(&repo(&policy.concat()));
    assert_eq!(code, 1);
    assert_eq!(one(&report, "risky-file")["waiver"], Value::Null);
}

#[test]
fn a_waiver_can_name_a_code_or_an_id() {
    let base = repo("");
    let id = one(&check(&base).1, "risky-file")["id"]
        .as_str()
        .unwrap()
        .to_string();
    for what in [
        format!("id = \"{id}\""),
        format!("id = \"#{}\"", &id[..8]),
        format!("id = \"{}\"", id[..8].to_uppercase()),
    ] {
        let (code, report) = check(&repo(&waiver(&what, "2999-12-31")));
        assert_eq!(code, 0, "{what}");
        assert_eq!(report["summary"]["waived"], 1, "{what}");
    }

    let packages = "<Project><ItemGroup>\n<PackageReference Include=\"Contoso.New\" Version=\"1.*\" />\n</ItemGroup></Project>\n";
    let policy = waiver(
        "rule = \"nuget.floating\"\npath = \"APP.csproj\"",
        "2999-12-31",
    );
    let repo = Repo::new(&[("plumb.toml", &policy)]);
    repo.branch("feature");
    repo.write("App.csproj", packages);
    let (_, report) = check(&repo);
    assert!(one(&report, "nuget.floating")["waiver"].is_object());
    assert_eq!(one(&report, "nuget.new-package")["waiver"], Value::Null);
}

#[test]
fn waived_findings_come_last() {
    let repo = repo(&for_workflows("2999-12-31"));
    repo.write("global.json", "{}");
    let (_, report) = check(&repo);
    let files: Vec<&Value> = report["findings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| &f["file"])
        .collect();
    assert_eq!(files, ["global.json", WORKFLOW]);
}

// ------------------------------------------------------------ not in force

#[test]
fn a_waiver_that_ended_does_not_count() {
    let repo = repo(&for_workflows("2020-01-31"));
    let (code, report) = check(&repo);
    assert_eq!(code, 1);
    let finding = one(&report, "risky-file");
    assert_eq!(finding["waiver"], Value::Null);
    assert!(message(finding).contains("the waiver by Jane Doe ended on 2020-01-31"));
}

#[test]
fn a_waiver_from_the_same_change_is_shown_and_not_applied() {
    let repo = repo("# nothing yet\n");
    repo.write(
        "plumb.toml",
        &format!("# nothing yet\n\n{}", for_workflows("2999-12-31")),
    );
    let (code, report) = check(&repo);
    assert_eq!(code, 1);
    for finding in all(&report, "risky-file") {
        assert_eq!(finding["waiver"], Value::Null);
    }
    let added = one(&report, "waiver.added");
    assert_eq!(added["severity"], "warning");
    assert_eq!(added["file"], "plumb.toml");
    assert_eq!(added["line"], 3);
    for part in [
        "adds a waiver",
        "`risky-file`",
        "`.github/workflows/**`",
        "Jane Doe",
        "2999-12-31",
        "Waits for #12",
        "no effect until it is in the base branch",
    ] {
        assert!(message(added).contains(part), "{part}: {}", message(added));
    }
}

#[test]
fn a_waiver_is_not_applied_from_the_first_policy_either() {
    let repo = Repo::new(&[(WORKFLOW, "on: push\n")]);
    repo.branch("feature");
    repo.write(WORKFLOW, "on: pull_request\n");
    repo.write("plumb.toml", &for_workflows("2999-12-31"));
    let (code, report) = check(&repo);
    assert_eq!(report["policy"]["source"], "worktree");
    assert_eq!(code, 1);
    assert_eq!(report["summary"]["waived"], 0);
    one(&report, "waiver.added");
}

#[test]
fn a_prolonged_waiver_is_shown_and_the_old_one_counts() {
    let repo = repo(&for_workflows("2020-01-31"));
    repo.write("plumb.toml", &for_workflows("2999-12-31"));
    let (code, report) = check(&repo);
    assert_eq!(code, 1);
    let changed = one(&report, "waiver.added");
    assert!(
        message(changed).contains("changes the waiver"),
        "{changed:#}"
    );
    assert!(message(changed).contains("2999-12-31"));
}

#[test]
fn waivers_that_stay_or_go_are_not_reported() {
    let policy = for_workflows("2999-12-31");
    let repo = repo(&policy);
    // Only its place in the file changes.
    repo.write("plumb.toml", &format!("# moved\n\n\n{policy}"));
    let (_, report) = check(&repo);
    assert!(all(&report, "waiver.added").is_empty());
    repo.write("plumb.toml", "");
    let (_, report) = check(&repo);
    assert!(all(&report, "waiver.added").is_empty());
    // The policy in the base branch still counts.
    assert_eq!(report["summary"]["waived"], 1);
}

#[test]
fn changes_of_the_policy_itself_cannot_be_waived() {
    let everything = ["risky-file", "policy-change"]
        .map(|rule| waiver(&format!("rule = \"{rule}\"\npath = \"**\""), "2999-12-31"))
        .concat();
    let repo = repo(&everything);
    let more = waiver("id = \"0123456789ab\"", "2999-12-31");
    repo.write("plumb.toml", &format!("{everything}{more}"));
    let (code, report) = check(&repo);
    assert_eq!(code, 1);
    let findings = report["findings"].as_array().unwrap();
    for finding in findings.iter().filter(|f| f["file"] == "plumb.toml") {
        assert_eq!(finding["waiver"], Value::Null, "{finding:#}");
    }
    assert_eq!(report["summary"]["waived"], 1);
    assert_eq!(report["summary"]["errors"], 1);
    assert_eq!(report["summary"]["warnings"], 1);
}

// ---------------------------------------------------------------- mistakes

#[test]
fn a_mistake_in_a_waiver_is_a_tool_error() {
    let rule = "rule = \"risky-file\"\npath = \"**\"\n";
    let rest = "reason = \"r\"\nowner = \"o\"\nuntil = 2999-12-31\n";
    for (text, part) in [
        (
            format!("{rule}owner = \"o\"\nuntil = 2999-12-31\n"),
            "reason",
        ),
        (
            format!("{rule}reason = \"r\"\nuntil = 2999-12-31\n"),
            "owner",
        ),
        (format!("{rule}reason = \"r\"\nowner = \"o\"\n"), "until"),
        (
            format!("{rule}reason = \" \"\nowner = \"o\"\nuntil = 2999-12-31\n"),
            "`reason` is empty",
        ),
        (
            format!("{rule}reason = \"r\"\nowner = \"o\"\nuntil = 2027-02-30\n"),
            "invalid date",
        ),
        (
            format!("{rule}reason = \"r\"\nowner = \"o\"\nuntil = 2027-02-20T10:00:00Z\n"),
            "`until` must be a date",
        ),
        (
            format!("rule = \"risky-files\"\npath = \"**\"\n{rest}"),
            "unknown rule `risky-files`",
        ),
        (
            format!("rule = \"risky-file\"\n{rest}"),
            "`rule` and `path`",
        ),
        (format!("path = \"**\"\n{rest}"), "`rule` and `path`"),
        (
            format!("id = \"0123456789ab\"\n{rule}{rest}"),
            "`rule` and `path`",
        ),
        (format!("id = \"0123\"\n{rest}"), "`id`"),
        (format!("id = \"not-an-id\"\n{rest}"), "`id`"),
        (
            format!("rule = \"risky-file\"\npath = \"a[\"\n{rest}"),
            "invalid glob",
        ),
        (format!("{rule}{rest}ticket = 1\n"), "ticket"),
        (format!("{rule}{rest}[[waiver]]\n{rule}{rest}"), "same"),
    ] {
        let run = human(&repo(&format!("[[waiver]]\n{text}")));
        assert_eq!(run.code, 2, "{text}\n{}", run.stdout);
        assert!(run.stderr.contains("invalid plumb.toml"), "{}", run.stderr);
        assert!(run.stderr.contains(part), "{part}: {}", run.stderr);
    }
}

// ---------------------------------------------- a policy that does not work

#[test]
fn a_change_that_breaks_the_policy_is_an_error() {
    let repo = repo("[nuget]\nallow = []\n");
    for (text, line, part) in [
        (
            "[nuget]\nallow = []\n[[waver]\n",
            Some(3),
            "invalid table header",
        ),
        ("[nuget]\nalow = []\n", Some(2), "unknown field `alow`"),
        ("[[waiver]]\nid = \"01234567\"\n", Some(1), "missing field"),
        (
            "[[protected]]\npath = \"a[\"\nowner = \"o\"\n",
            None,
            "invalid glob `a[`",
        ),
    ] {
        repo.write("plumb.toml", text);
        let (code, report) = check(&repo);
        assert_eq!(code, 1);
        let finding = one(&report, "policy.invalid");
        assert_eq!(finding["severity"], "error");
        assert_eq!(finding["file"], "plumb.toml");
        assert_eq!(finding["line"], line.map_or(Value::Null, Value::from));
        assert!(message(finding).contains(part), "{}", message(finding));
        assert!(message(finding).contains("exit code 2"));
    }
}

#[test]
fn a_policy_that_works_or_is_deleted_is_not_invalid() {
    let repo = repo("[nuget]\nallow = []\n");
    repo.write("plumb.toml", "[nuget]\nallow = [\"A.B\"]\n");
    assert!(all(&check(&repo).1, "policy.invalid").is_empty());
    repo.remove("plumb.toml");
    assert!(all(&check(&repo).1, "policy.invalid").is_empty());
}

#[test]
fn a_broken_policy_can_be_deleted() {
    let repo = repo("[[broken\n");
    repo.write("other.toml", "");
    repo.remove("plumb.toml");
    let args = ["check", "--base", "main", "--format", "json"];
    let run = repo.plumb(&[&args[..], &["--policy", "other.toml"]].concat());
    assert_eq!(run.code, 1, "stderr: {}", run.stderr);
    let report = run.json();
    assert!(all(&report, "policy.invalid").is_empty());
    assert_eq!(all(&report, "risky-file").len(), 2);
}

#[test]
fn values_of_a_broken_policy_are_not_repeated() {
    let repo = repo("");
    let secret = "https://user:hunter2@nuget.example.com/index.json";
    repo.write(
        "plumb.toml",
        &format!("[nuget]\nallowed_sources = \"{secret}\"\n"),
    );
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    one(&run.json(), "policy.invalid");
    assert!(!format!("{}{}", run.stdout, run.stderr).contains("hunter2"));
}
