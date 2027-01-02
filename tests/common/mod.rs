//! Helpers for the end-to-end tests: throwaway git repositories and a way to
//! run the real `plumb` binary in them. They need `git` on PATH.

// Every test binary compiles this file, and not every one uses all of it.
#![allow(dead_code)]

use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}):\n{}", self.stdout))
    }
}

pub struct Repo {
    pub dir: TempDir,
}

/// Keeps the host's git configuration (hooks, signing, init.defaultBranch)
/// out of the tests.
pub fn isolate(cmd: &mut Command, home: &Path) {
    cmd.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("no-such-gitconfig"))
        .env("GIT_TERMINAL_PROMPT", "0");
}

impl Repo {
    /// A repository on branch `main` with one commit.
    pub fn new(files: &[(&str, &str)]) -> Self {
        let repo = Repo {
            dir: tempfile::tempdir().expect("temp dir"),
        };
        repo.git(&["init", "-q"]);
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]);
        for (path, text) in files {
            repo.write(path, text);
        }
        repo.commit("base");
        repo
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn git(&self, args: &[&str]) {
        let mut cmd = Command::new("git");
        isolate(&mut cmd, self.path());
        let out = cmd
            .current_dir(self.path())
            .args([
                "-c",
                "user.name=plumb-test",
                "-c",
                "user.email=plumb-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Runs git with `input` on its standard input; gives its trimmed output.
    pub fn git_input(&self, args: &[&str], input: &[u8]) -> String {
        let mut cmd = Command::new("git");
        isolate(&mut cmd, self.path());
        let mut child = cmd
            .current_dir(self.path())
            // Git for Windows would skip names that Windows does not allow.
            .args(["-c", "core.protectNTFS=false"])
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("run git");
        child.stdin.take().unwrap().write_all(input).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "git {args:?} failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// Puts a file into the index only, so its name can be one that the file
    /// system does not allow. It is marked like a file outside a sparse
    /// checkout: git does not expect it on disk.
    pub fn stage_only(&self, name: &[u8], text: &str) {
        let id = self.git_input(&["hash-object", "-w", "--stdin"], text.as_bytes());
        let entry = [format!("100644 {id} 0\t").as_bytes(), name, b"\0"].concat();
        self.git_input(&["update-index", "-z", "--index-info"], &entry);
        let name = [name, b"\0"].concat();
        self.git_input(&["update-index", "-z", "--skip-worktree", "--stdin"], &name);
        let listed = self.git_input(&["ls-files", "-s", "-z"], b"");
        assert!(listed.contains(&id), "git did not accept the file name");
    }

    pub fn write(&self, rel: &str, text: &str) {
        self.write_bytes(rel, text.as_bytes());
    }

    pub fn write_bytes(&self, rel: &str, bytes: &[u8]) {
        let p = self.path().join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create dirs");
        }
        fs::write(p, bytes).expect("write file");
    }

    pub fn remove(&self, rel: &str) {
        fs::remove_file(self.path().join(rel)).expect("remove file");
    }

    pub fn commit(&self, msg: &str) {
        self.git(&["add", "-A"]);
        self.git(&["commit", "-q", "-m", msg]);
    }

    pub fn branch(&self, name: &str) {
        self.git(&["checkout", "-q", "-b", name]);
    }

    pub fn plumb(&self, args: &[&str]) -> Run {
        self.plumb_env(args, &[])
    }

    pub fn plumb_env(&self, args: &[&str], env: &[(&str, &str)]) -> Run {
        self.run_plumb(self.path(), args, env)
    }

    /// Runs plumb in a folder of the repository.
    pub fn plumb_in(&self, folder: &str, args: &[&str]) -> Run {
        self.run_plumb(&self.path().join(folder), args, &[])
    }

    fn run_plumb(&self, dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Run {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_plumb"));
        isolate(&mut cmd, self.path());
        for (key, value) in env {
            cmd.env(key, value);
        }
        let out = cmd.current_dir(dir).args(args).output().expect("run plumb");
        Run {
            code: out.status.code().expect("plumb was killed by a signal"),
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }
    }
}
