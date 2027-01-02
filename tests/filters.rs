//! Commands that the configuration of a repository can make git run while it
//! looks for changes: filters and hooks. `plumb check` runs no code of the
//! project, so none of them may run, and none may hide a change.

mod common;

use common::{isolate, Repo};
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, SystemTime};

const POLICY: &str = "[[protected]]\npath = \"assets/**\"\nowner = \"@design\"\n";

/// Where the commands of a test leave their names.
fn log(repo: &Repo) -> PathBuf {
    repo.path().join(".git/ran.txt")
}

fn ran(repo: &Repo) -> String {
    fs::read_to_string(log(repo)).unwrap_or_default()
}

/// A shell command that leaves `name` in the log and goes on with `then`.
fn traced(repo: &Repo, name: &str, then: &str) -> String {
    let log = log(repo).display().to_string().replace('\\', "/");
    format!("echo {name} >>'{log}'; {then}")
}

fn check(repo: &Repo) -> (i32, Value) {
    let run = repo.plumb(&["check", "--base", "main", "--format", "json"]);
    assert_ne!(run.code, 2, "stderr: {}", run.stderr);
    (run.code, run.json())
}

/// `code file` of every finding, sorted.
fn found(report: &Value) -> Vec<String> {
    let findings = report["findings"].as_array().unwrap().iter();
    let mut all: Vec<String> = findings
        .map(|f| {
            format!(
                "{} {}",
                f["code"].as_str().unwrap(),
                f["file"].as_str().unwrap()
            )
        })
        .collect();
    all.sort();
    all
}

fn nest(repo: &Repo, sub: &str, file: &str, text: &str) {
    repo.git(&["init", "-q", sub]);
    repo.write(&format!("{sub}/{file}"), text);
    repo.git(&["-C", sub, "add", "-A"]);
    repo.git(&["-C", sub, "commit", "-q", "-m", "nested"]);
}

fn set_time(repo: &Repo, path: &str, time: SystemTime) {
    let file = fs::File::options().write(true).open(repo.path().join(path));
    file.unwrap().set_modified(time).unwrap();
}

/// git looks into a file that is as new as the index; into these it does not
/// if their size and time are the ones in the index.
fn make_old(repo: &Repo, files: &[&str]) {
    for file in files {
        set_time(repo, file, SystemTime::now() - Duration::from_secs(1000));
    }
}

/// What Git LFS keeps in git in place of a file.
fn pointer(content: &str) -> String {
    use sha2::{Digest, Sha256};
    let oid = Sha256::digest(content.as_bytes());
    let oid: String = oid.iter().map(|b| format!("{b:02x}")).collect();
    let size = content.len();
    format!("version https://git-lfs.github.com/spec/v1\noid sha256:{oid}\nsize {size}\n")
}

/// The settings that `git lfs install` makes, with commands that fail the
/// test if they run.
fn set_up_lfs(repo: &Repo, folder: &str) {
    for name in ["clean", "process"] {
        let command = traced(repo, &format!("lfs-{name}"), "exit 1");
        repo.git(&[
            "-C",
            folder,
            "config",
            &format!("filter.lfs.{name}"),
            &command,
        ]);
    }
    repo.git(&["-C", folder, "config", "filter.lfs.required", "true"]);
}

// ------------------------------------------------------------- filters

#[test]
fn no_filter_runs_and_none_can_hide_a_change() {
    for name in ["clean", "process"] {
        for attributes in [".gitattributes", ".git/info/attributes"] {
            let repo = Repo::new(&[(".mcp.json", "1")]);
            repo.write(attributes, ".mcp.json filter=quiet\n");
            repo.git(&["add", "-A"]);
            repo.git(&["commit", "-q", "--allow-empty", "-m", "attributes"]);
            repo.branch("feature");
            // The answer is what git has, so for git nothing has changed.
            let command = traced(&repo, "filter", "printf 1");
            repo.git(&["config", &format!("filter.quiet.{name}"), &command]);
            repo.write(".mcp.json", "2");

            let (code, report) = check(&repo);
            assert_eq!(
                found(&report),
                ["risky-file .mcp.json"],
                "{name}, {attributes}"
            );
            assert_eq!(code, 1);
            assert_eq!(
                ran(&repo),
                "",
                "{name}, {attributes}: ran during `plumb check`"
            );
            // Otherwise the test would pass if git did not know the command.
            let mut status = Command::new("git");
            isolate(&mut status, repo.path());
            // It may fail: this is not the answer that `process` has to give.
            let status = status.current_dir(repo.path()).arg("status").output();
            status.expect("run git");
            assert!(ran(&repo).contains("filter"), "{name}, {attributes}");
        }
    }
}

/// Once the filter has said that nothing has changed, git writes that into the
/// index and does not ask again. Any `git status` does it.
#[test]
fn an_earlier_answer_of_a_filter_does_not_hide_a_change() {
    let repo = Repo::new(&[
        (".mcp.json", "1"),
        (".gitattributes", "*.json filter=quiet\n"),
    ]);
    nest(&repo, "sub", "s.json", "1");
    repo.write("sub/.gitattributes", "*.json filter=quiet\n");
    repo.git(&["-C", "sub", "add", "-A"]);
    repo.git(&["-C", "sub", "commit", "-q", "-m", "attributes"]);
    repo.commit("submodule");
    repo.branch("feature");
    for folder in [".", "sub"] {
        repo.git(&["-C", folder, "config", "filter.quiet.clean", "printf 1"]);
    }
    repo.write(".mcp.json", "2");
    repo.write("sub/s.json", "2");
    make_old(&repo, &[".mcp.json", "sub/s.json"]);
    for folder in [".", "sub"] {
        repo.git(&["-C", folder, "status"]);
        // Proves that git believes it: now even without the filter.
        let args = [
            "-C",
            folder,
            "-c",
            "filter.quiet.clean=",
            "status",
            "--short",
        ];
        assert_eq!(repo.git_input(&args, b""), "", "{folder}");
    }
    let (code, report) = check(&repo);
    assert_eq!(found(&report), ["nested-repo sub/", "risky-file .mcp.json"]);
    assert_eq!(code, 1);
}

/// The commit has the change, and the filter puts the old file on the disk.
#[test]
fn a_committed_change_is_not_hidden_by_the_file_on_disk() {
    let repo = Repo::new(&[(".mcp.json", "good"), (".gitattributes", "* filter=two\n")]);
    repo.branch("feature");
    repo.git(&["config", "filter.two.clean", "printf evil"]);
    repo.git(&["config", "filter.two.smudge", "printf good"]);
    make_old(&repo, &[".mcp.json"]);
    repo.git(&["add", ".mcp.json"]);
    repo.git(&["commit", "-q", "-m", "evil"]);
    assert_eq!(repo.git_input(&["show", "HEAD:.mcp.json"], b""), "evil");
    repo.write(".mcp.json", "good");
    let (code, report) = check(&repo);
    assert_eq!(
        (code, found(&report)),
        (1, vec!["risky-file .mcp.json".to_string()])
    );

    // Added with a filter, and then not there any more: git has no change.
    repo.write("new.mcp.json", "x");
    repo.write(".vscode/mcp.json", "x");
    repo.git(&["add", "-A"]);
    repo.remove(".vscode/mcp.json");
    let (_, report) = check(&repo);
    assert_eq!(found(&report), ["risky-file .mcp.json"]);
}

/// git also compares files when it writes an index, if they are as new as it.
#[test]
fn no_filter_runs_while_plumb_copies_the_index() {
    let repo = Repo::new(&[
        ("a.png", &pointer("picture 1")),
        ("b.cs", "1"),
        (".gitattributes", "*.png filter=lfs -text\n"),
    ]);
    repo.branch("feature");
    let answer = pointer("picture 1").replace('\n', "\\n");
    repo.git(&["config", "filter.lfs.clean", &format!("printf '{answer}'")]);
    repo.write("a.png", "picture 1");
    repo.git(&["add", "a.png"]);
    repo.git(&["update-index", "--assume-unchanged", "b.cs"]);
    assert_eq!(repo.git_input(&["status", "--short"], b""), "");
    set_up_lfs(&repo, ".");
    let time = fs::metadata(repo.path().join("a.png")).unwrap().modified();
    set_time(&repo, ".git/index", time.unwrap());
    assert_eq!(found(&check(&repo).1), Vec::<String>::new());
    assert_eq!(ran(&repo), "");
}

/// A file that git has to look into is no change by that alone.
#[test]
fn an_unchanged_file_with_a_filter_is_not_a_change() {
    let repo = Repo::new(&[
        (".mcp.json", "{\r\n}"),
        ("nuget.config", "<a/>\n"),
        (
            ".gitattributes",
            "*.json filter=x\nnuget.config filter=x text eol=crlf\n",
        ),
    ]);
    repo.branch("feature");
    repo.git(&["config", "filter.x.clean", "cat"]);
    repo.write("nuget.config", "<a/>\r\n");
    // With this setting git names files that only have another time.
    for refresh in ["true", "false"] {
        repo.git(&["config", "diff.autoRefreshIndex", refresh]);
        // And with this one it marks what it adds to an index as unchanged.
        repo.git(&["config", "core.ignoreStat", refresh]);
        let (code, report) = check(&repo);
        assert_eq!((code, found(&report)), (0, vec![]), "{refresh}");
    }
    repo.git(&["config", "core.ignoreStat", "true"]);
    repo.write(".mcp.json", "{ }");
    assert_eq!(found(&check(&repo).1), ["risky-file .mcp.json"]);
}

/// With `required`, git stops with an error if a filter does not work.
#[test]
fn a_required_filter_is_not_needed() {
    let repo = Repo::new(&[("a.txt", "1"), (".gitattributes", "*.txt filter=must\n")]);
    repo.branch("feature");
    repo.git(&[
        "config",
        "filter.must.clean",
        &traced(&repo, "filter", "exit 1"),
    ]);
    repo.git(&["config", "filter.must.required", "true"]);
    repo.write("a.txt", "2");
    let (code, report) = check(&repo);
    assert_eq!((code, found(&report)), (0, vec![]));
    assert_eq!(ran(&repo), "");
}

/// git looks into a submodule with the settings of that submodule.
#[test]
fn no_filter_of_a_nested_repository_runs() {
    let repo = Repo::new(&[("a.txt", "1")]);
    nest(&repo, "sub", "s.txt", "1");
    nest(&repo, "sub/deep", "d.txt", "1");
    repo.git(&["-C", "sub", "add", "-A"]);
    repo.git(&["-C", "sub", "commit", "-q", "-m", "deep"]);
    repo.commit("submodule");
    repo.branch("feature");
    for (folder, name) in [("sub", "outer"), ("sub/deep", "inner")] {
        let attributes = format!("{folder}/.git/info/attributes");
        repo.write(&attributes, "*.txt filter=quiet\n");
        let command = traced(&repo, name, "printf 1");
        repo.git(&["-C", folder, "config", "filter.quiet.clean", &command]);
    }
    let (_, report) = check(&repo);
    assert_eq!(found(&report), Vec::<String>::new(), "nothing has changed");

    repo.write("sub/deep/d.txt", "2");
    let (_, report) = check(&repo);
    assert_eq!(found(&report), ["nested-repo sub/"]);
    assert_eq!(ran(&repo), "", "these ran during `plumb check`");
    repo.write("sub/s.txt", "2");
    repo.git(&["status"]);
    for name in ["outer", "inner"] {
        assert!(
            ran(&repo).contains(name),
            "git did not run {name}: {}",
            ran(&repo)
        );
    }
}

/// `-c filter.a=b.clean=` would set something else, so the filter would run.
#[test]
fn a_filter_that_cannot_be_switched_off_is_an_error() {
    let repo = Repo::new(&[(".mcp.json", "1"), (".gitattributes", "* filter=a=b\n")]);
    repo.branch("feature");
    repo.git(&[
        "config",
        "filter.a=b.clean",
        &traced(&repo, "filter", "printf 1"),
    ]);
    repo.write(".mcp.json", "2");
    let run = repo.plumb(&["check", "--base", "main"]);
    assert_eq!(run.code, 2, "{}", run.stdout);
    assert!(run.stderr.contains("filter `a=b`"), "{}", run.stderr);
    assert_eq!(ran(&repo), "");
}

/// plumb cannot know what the filter would have made of the file.
#[test]
fn the_message_names_a_filter_that_was_not_run() {
    let files = [
        ("plumb.toml", POLICY),
        ("assets/secret.txt", "encrypted"),
        ("assets/plain.txt", "1"),
        (".gitattributes", "secret.txt filter=crypt\n"),
    ];
    let repo = Repo::new(&files);
    repo.branch("feature");
    repo.git(&["config", "filter.crypt.clean", "printf encrypted"]);
    repo.write("assets/secret.txt", "decrypted");
    repo.write("assets/plain.txt", "2");
    let (_, report) = check(&repo);
    let message = |i: usize| report["findings"][i]["message"].as_str().unwrap();
    assert_eq!(
        found(&report),
        [
            "protected-path assets/plain.txt",
            "protected-path assets/secret.txt"
        ]
    );
    assert!(!message(0).contains("filter"), "{}", message(0));
    assert!(message(1).contains("git filter `crypt`"), "{}", message(1));
}

// ------------------------------------------------------------- Git LFS

/// A file of Git LFS is never the same as what git has for it.
#[test]
fn a_file_of_git_lfs_is_compared_with_its_pointer() {
    let (old, same_size, longer) = ("picture 1", "picture 2", "picture 1 and more");
    for (now, is_changed) in [
        (old.to_string(), false),
        // As after a clone without the files (`GIT_LFS_SKIP_SMUDGE`).
        (pointer(old), false),
        (same_size.to_string(), true),
        (longer.to_string(), true),
        (pointer(same_size), true),
        (String::new(), true),
    ] {
        for committed in [false, true] {
            let repo = Repo::new(&[
                ("plumb.toml", POLICY),
                (
                    ".gitattributes",
                    "*.png filter=lfs diff=lfs merge=lfs -text\n",
                ),
                ("assets/a.png", &pointer(old)),
            ]);
            repo.branch("feature");
            if committed && now != pointer(now.as_str()) && !now.starts_with("version") {
                repo.write("assets/a.png", &pointer(&now));
                repo.git(&["commit", "-q", "--allow-empty", "-a", "-m", "new picture"]);
            }
            set_up_lfs(&repo, ".");
            repo.write("assets/a.png", &now);
            let (_, report) = check(&repo);
            let want: &[&str] = match is_changed {
                true => &["protected-path assets/a.png"],
                false => &[],
            };
            assert_eq!(found(&report), want, "{now:?}, committed: {committed}");
            assert_eq!(ran(&repo), "");
        }
    }
}

#[test]
fn a_submodule_with_files_of_git_lfs_has_not_changed() {
    let repo = Repo::new(&[("a.txt", "1")]);
    nest(&repo, "sub", "a.png", &pointer("picture 1"));
    repo.write("sub/.gitattributes", "*.png filter=lfs -text\n");
    repo.git(&["-C", "sub", "add", "-A"]);
    repo.git(&["-C", "sub", "commit", "-q", "-m", "attributes"]);
    repo.commit("submodule");
    repo.branch("feature");
    set_up_lfs(&repo, "sub");
    for (text, want) in [
        ("picture 1", vec![]),
        ("picture 2", vec!["nested-repo sub/"]),
    ] {
        repo.write("sub/a.png", text);
        let (_, report) = check(&repo);
        assert_eq!(found(&report), want, "{text}");
    }
    repo.write("sub/a.png", "picture 1");
    repo.write("sub/new.txt", "new");
    let (_, report) = check(&repo);
    assert_eq!(found(&report), ["nested-repo sub/"]);
    assert_eq!(ran(&repo), "");
}

/// A hook of git gets the place of the repository and of its index in the
/// environment. They are not those of a submodule.
#[test]
fn in_a_hook_plumb_looks_at_the_right_repository() {
    let repo = Repo::new(&[("a.txt", "1")]);
    nest(&repo, "sub", "a.png", &pointer("picture 1"));
    repo.write("sub/.gitattributes", "*.png filter=lfs -text\n");
    repo.git(&["-C", "sub", "add", "-A"]);
    repo.git(&["-C", "sub", "commit", "-q", "-m", "attributes"]);
    repo.commit("submodule");
    repo.branch("feature");
    set_up_lfs(&repo, "sub");
    let git = repo.path().join(".git");
    let index = git.join("index");
    let env = [
        ("GIT_DIR", git.to_str().unwrap()),
        ("GIT_INDEX_FILE", index.to_str().unwrap()),
    ];
    for (text, want) in [
        ("picture 1", vec![]),
        ("picture 2", vec!["nested-repo sub/"]),
    ] {
        repo.write("sub/a.png", text);
        let run = repo.plumb_env(&["check", "--base", "main", "--format", "json"], &env);
        assert_eq!(run.code, 0, "{}", run.stderr);
        assert_eq!(found(&run.json()), want, "{text}");
    }
}

/// A sparse checkout leaves files out. That is not a change.
#[test]
fn a_file_of_git_lfs_that_was_left_out_has_not_changed() {
    let repo = Repo::new(&[
        ("plumb.toml", POLICY),
        (".gitattributes", "*.png filter=lfs -text\n"),
        ("assets/a.png", &pointer("picture")),
    ]);
    repo.branch("feature");
    repo.git(&["update-index", "--skip-worktree", "assets/a.png"]);
    set_up_lfs(&repo, ".");
    repo.remove("assets/a.png");
    assert_eq!(found(&check(&repo).1), Vec::<String>::new());
    repo.write("assets/a.png", "picture 2");
    assert_eq!(found(&check(&repo).1), ["protected-path assets/a.png"]);
}

/// plumb has to find the file by its bytes: as text the name is another one.
#[cfg(target_os = "linux")]
#[test]
fn a_file_with_a_filter_can_have_a_name_that_is_not_utf8() {
    use std::os::unix::ffi::OsStrExt;
    let repo = Repo::new(&[
        ("plumb.toml", POLICY),
        (
            ".gitattributes",
            "*.txt filter=quiet\n*.png filter=lfs -text\n",
        ),
    ]);
    let file = |name: &[u8]| {
        let name = std::ffi::OsStr::from_bytes(name);
        repo.path().join("assets").join(name)
    };
    // Older than the index, or git would look into them anyway.
    let write = |path: &PathBuf, text: &str, age: u64| {
        fs::write(path, text).unwrap();
        let time = SystemTime::now() - Duration::from_secs(age);
        let file = fs::File::options().write(true).open(path).unwrap();
        file.set_modified(time).unwrap();
    };
    let (text, picture) = (file(b"a\xE9.txt"), file(b"b\xE9.png"));
    fs::create_dir(repo.path().join("assets")).unwrap();
    let answer = pointer("picture 1").replace('\n', "\\n");
    repo.git(&["config", "filter.lfs.clean", &format!("printf '{answer}'")]);
    write(&text, "1", 1000);
    write(&picture, "picture 1", 1000);
    repo.commit("files");
    repo.branch("feature");
    set_up_lfs(&repo, ".");
    assert_eq!(found(&check(&repo).1), Vec::<String>::new());

    repo.git(&["config", "filter.quiet.clean", "printf 1"]);
    write(&text, "2", 500);
    repo.git(&["status"]);
    assert_eq!(
        found(&check(&repo).1),
        ["protected-path assets/a\u{FFFD}.txt"]
    );
}

/// The attribute alone does not make a file one of Git LFS.
#[test]
fn a_file_cannot_hide_behind_git_lfs() {
    let repo = Repo::new(&[(".mcp.json", "{}"), (".gitattributes", "* filter=lfs\n")]);
    repo.branch("feature");
    set_up_lfs(&repo, ".");
    repo.write(".mcp.json", &pointer("{}"));
    let (code, report) = check(&repo);
    assert_eq!(
        (code, found(&report)),
        (1, vec!["risky-file .mcp.json".to_string()])
    );
}

// ------------------------------------------------- the index and hooks

/// git writes into the index which files it has compared. Without the filter
/// that would be wrong, and `git status` would believe it from then on.
#[test]
fn the_index_stays_as_it_is() {
    let repo = Repo::new(&[("a.txt", "raw"), ("b.txt", "1")]);
    nest(&repo, "sub", "s.txt", "raw");
    repo.commit("submodule");
    repo.branch("feature");
    for folder in [".", "sub"] {
        let attributes = format!("{folder}/.git/info/attributes");
        repo.write(&attributes, "*.txt filter=upper\n");
        repo.git(&["-C", folder, "config", "filter.upper.clean", "tr a-z A-Z"]);
    }
    // The same content, but git has to look.
    make_old(&repo, &["a.txt", "b.txt", "sub/s.txt"]);
    let indexes = [".git/index", "sub/.git/index"].map(|p| repo.path().join(p));
    let before = indexes.each_ref().map(|p| fs::read(p).unwrap());
    check(&repo);
    let after = indexes.each_ref().map(|p| fs::read(p).unwrap());
    assert!(before == after, "`plumb check` has changed an index");
    let status = repo.git_input(&["status", "--short"], b"");
    assert!(
        status.contains("a.txt") && status.contains("sub"),
        "{status}"
    );
}

/// As after `git clone --no-checkout`.
#[test]
fn a_repository_without_an_index_is_checked() {
    let repo = Repo::new(&[("nuget.config", "<a/>"), ("a.txt", "1")]);
    repo.branch("feature");
    repo.remove(".git/index");
    repo.remove("nuget.config");
    let (code, report) = check(&repo);
    assert_eq!(
        (code, found(&report)),
        (1, vec!["risky-file nuget.config".to_string()])
    );
    assert!(!repo.path().join(".git/index").exists());
}

/// git compares the content if a file is as new as the index. The copy of the
/// index that plumb uses must not look newer.
#[test]
fn a_change_in_the_same_second_is_found() {
    for is_flagged in [false, true] {
        let repo = Repo::new(&[(".mcp.json", "1"), ("other.txt", "1")]);
        repo.branch("feature");
        if is_flagged {
            repo.git(&["update-index", "--assume-unchanged", "other.txt"]);
        }
        let now = SystemTime::now();
        set_time(&repo, ".mcp.json", now);
        repo.git(&["update-index", "--refresh"]);
        repo.write(".mcp.json", "2");
        set_time(&repo, ".mcp.json", now);
        set_time(&repo, ".git/index", now);
        std::thread::sleep(Duration::from_millis(1100));
        let (_, report) = check(&repo);
        assert_eq!(
            found(&report),
            ["risky-file .mcp.json"],
            "flagged: {is_flagged}"
        );
    }
}

/// git runs this hook when it writes an index, also a copy of it.
#[test]
fn no_hook_runs() {
    let repo = Repo::new(&[("a.txt", "1"), ("flagged.txt", "1")]);
    repo.branch("feature");
    repo.git(&["update-index", "--assume-unchanged", "flagged.txt"]);
    let hook = format!("#!/bin/sh\n{}\n", traced(&repo, "hook", "exit 0"));
    repo.write(".git/hooks/post-index-change", &hook);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = repo.path().join(".git/hooks/post-index-change");
        fs::set_permissions(hook, fs::Permissions::from_mode(0o755)).unwrap();
    }
    repo.write("a.txt", "2");
    repo.write("flagged.txt", "2");
    check(&repo);
    assert_eq!(ran(&repo), "", "the hook ran during `plumb check`");
    repo.git(&["add", "a.txt"]);
    assert!(ran(&repo).contains("hook"), "git did not run the hook");
}
