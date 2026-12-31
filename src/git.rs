use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Added,
    Modified,
    Deleted,
}

impl Status {
    pub fn verb(self) -> &'static str {
        match self {
            Status::Added => "added",
            Status::Modified => "modified",
            Status::Deleted => "deleted",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChangedFile {
    pub status: Status,
    /// Path relative to the repository root, with `/` separators.
    pub path: String,
}

#[derive(Debug, Default)]
pub struct ChangeSet {
    pub root: PathBuf,
    /// Commit the changes are measured from (merge-base of base ref and HEAD).
    pub merge_base: String,
    pub head: String,
    pub files: Vec<ChangedFile>,
}

impl ChangeSet {
    /// Current (working tree) content of a text file (see [`decode`]), or
    /// `None` if it cannot be read.
    pub fn read_new(&self, path: &str) -> Option<String> {
        let bytes = std::fs::read(self.root.join(path)).ok()?;
        Some(decode(&bytes))
    }

    /// Content of a file at the merge-base commit; `None` if it did not exist there.
    pub fn read_old(&self, path: &str) -> Result<Option<String>> {
        show(&self.root, &self.merge_base, path)
    }
}

/// Text of a file: UTF-16 if it starts with that byte order mark, otherwise
/// UTF-8. Invalid sequences are replaced, so this is for text files only.
fn decode(bytes: &[u8]) -> String {
    let (rest, big_endian) = match bytes {
        [0xFF, 0xFE, rest @ ..] => (rest, false),
        [0xFE, 0xFF, rest @ ..] => (rest, true),
        _ => return String::from_utf8_lossy(bytes).into_owned(),
    };
    let (pairs, cut_off) = rest.as_chunks::<2>();
    let units = pairs.iter().map(|pair| match big_endian {
        true => u16::from_be_bytes(*pair),
        false => u16::from_le_bytes(*pair),
    });
    let mut text: String = char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !cut_off.is_empty() {
        text.push(char::REPLACEMENT_CHARACTER);
    }
    text
}

fn run_git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let out = run_git_raw(dir, args)?;
    Ok(String::from_utf8_lossy(&out).into_owned())
}

fn run_git_raw(dir: Option<&Path>, args: &[&str]) -> Result<Vec<u8>> {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotePath=false"]);
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    cmd.args(args);

    let out = cmd
        .output()
        .context("failed to run `git` (is it installed and on PATH?)")?;
    if !out.status.success() {
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Content of a text file (see [`decode`]) that is known to exist at `rev`.
/// Fails if it does not.
pub fn blob(root: &Path, rev: &str, path: &str) -> Result<String> {
    let spec = format!("{rev}:{path}");
    let bytes = run_git_raw(Some(root), &["cat-file", "blob", spec.as_str()])?;
    Ok(decode(&bytes))
}

/// Contents of `path` at commit `rev`, or `None` if it does not exist there.
///
/// Only "the path is absent" gives `None`. Any other git failure (bad
/// revision, corrupt repository) is an error, so a broken checkout can never
/// be mistaken for "no policy at the base commit".
pub fn show(root: &Path, rev: &str, path: &str) -> Result<Option<String>> {
    // `ls-tree` exits non-zero for a bad revision but succeeds with empty
    // output when the path is simply not in that tree.
    let listing = run_git(Some(root), &["ls-tree", "--name-only", rev, "--", path])?;
    if listing.trim().is_empty() {
        return Ok(None);
    }
    blob(root, rev, path).map(Some)
}

/// Every file path in the tree of `rev`.
pub fn list_files(root: &Path, rev: &str) -> Result<Vec<String>> {
    let out = run_git(Some(root), &["ls-tree", "-r", "--name-only", "-z", rev])?;
    Ok(out
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect())
}

fn ref_exists(name: &str) -> bool {
    let spec = format!("{name}^{{commit}}");
    run_git(None, &["rev-parse", "--verify", "--quiet", spec.as_str()]).is_ok()
}

/// The ref to compare against when `--base` is not given: the remote's
/// default branch (`origin/HEAD`) if known, otherwise the first of
/// `main`, `master`, `origin/main`, `origin/master` that exists.
pub fn default_base() -> Result<String> {
    if let Ok(out) = run_git(
        None,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
    ) {
        let name = out.trim();
        if !name.is_empty() && ref_exists(name) {
            return Ok(name.to_string());
        }
    }
    for candidate in ["main", "master", "origin/main", "origin/master"] {
        if ref_exists(candidate) {
            return Ok(candidate.to_string());
        }
    }
    bail!("cannot detect the default branch (tried origin/HEAD, main, master); pass --base <ref>")
}

/// Top-level directory of the repository containing the current directory.
pub fn repo_root() -> Result<PathBuf> {
    Ok(PathBuf::from(
        run_git(None, &["rev-parse", "--show-toplevel"])?.trim(),
    ))
}

/// Where plumb keeps its local data (run log, labels): `plumb` inside the
/// repository's common git directory. That is outside the working tree, so
/// it never shows up as a change, and linked worktrees share it.
pub fn data_dir(root: &Path) -> Result<PathBuf> {
    let out = run_git(Some(root), &["rev-parse", "--git-common-dir"])?;
    let p = PathBuf::from(out.trim());
    // Relative to `root` in a normal checkout, absolute in a linked worktree.
    let common = if p.is_absolute() { p } else { root.join(p) };
    Ok(common.join("plumb"))
}

/// Changes between `merge-base(base, HEAD)` and the working tree,
/// including staged, unstaged and untracked files. This is what an agent
/// has produced so far, whether or not it has committed.
pub fn collect_changes(base: &str) -> Result<ChangeSet> {
    let root = repo_root()?;
    let r = root.as_path();

    let merge_base = run_git(Some(r), &["merge-base", base, "HEAD"])
        .with_context(|| {
            format!("cannot find a merge base with `{base}` (does it exist? try --base <ref>)")
        })?
        .trim()
        .to_string();
    let head = run_git(Some(r), &["rev-parse", "HEAD"])?.trim().to_string();

    // `-z` keeps unusual file names (tabs, newlines) intact.
    let diff = run_git(
        Some(r),
        &[
            "diff",
            "--name-status",
            "-z",
            "--no-renames",
            merge_base.as_str(),
        ],
    )?;
    let mut files = parse_name_status_z(&diff);

    let untracked = run_git(
        Some(r),
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?;
    files.extend(
        untracked
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| ChangedFile {
                status: Status::Added,
                path: p.to_string(),
            }),
    );

    Ok(ChangeSet {
        root,
        merge_base,
        head,
        files,
    })
}

/// Parses `git diff --name-status -z --no-renames`: `STATUS NUL PATH NUL ...`.
fn parse_name_status_z(output: &str) -> Vec<ChangedFile> {
    let mut parts = output.split('\0');
    let mut files = Vec::new();
    while let Some(code) = parts.next() {
        if code.is_empty() {
            continue;
        }
        // The empty string after the final NUL is not a path.
        let Some(path) = parts.next().filter(|p| !p.is_empty()) else {
            break;
        };
        let status = match code.chars().next() {
            Some('A') => Status::Added,
            Some('D') => Status::Deleted,
            _ => Status::Modified,
        };
        files.push(ChangedFile {
            status,
            path: path.to_string(),
        });
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_utf8_and_utf16() {
        assert_eq!(decode("a\u{20ac}".as_bytes()), "a\u{20ac}");
        assert_eq!(decode(b""), "");
        assert_eq!(decode(b"\xFF\xFEa\0\xAC\x20"), "a\u{20ac}");
        assert_eq!(decode(b"\xFE\xFF\0a\x20\xAC"), "a\u{20ac}");
        // A character outside the basic plane takes two units.
        assert_eq!(decode(b"\xFF\xFE\x3D\xD8\x00\xDE"), "\u{1F600}");
        // Damage stays visible: half a pair, half a unit, invalid UTF-8.
        assert_eq!(decode(b"\xFF\xFE\x3D\xD8a\0"), "\u{fffd}a");
        assert_eq!(decode(b"\xFF\xFEa\0b"), "a\u{fffd}");
        assert_eq!(decode(b"a\xFF"), "a\u{fffd}");
    }

    #[test]
    fn parses_name_status_z() {
        let files = parse_name_status_z("A\0src/new.ts\0M\0package.json\0D\0old file.ts\0");
        assert_eq!(files.len(), 3);
        assert_eq!(files[0].status, Status::Added);
        assert_eq!(files[1].path, "package.json");
        assert_eq!(files[1].status, Status::Modified);
        assert_eq!(files[2].status, Status::Deleted);
        assert_eq!(files[2].path, "old file.ts");
    }

    #[test]
    fn parses_empty_and_truncated_output() {
        assert!(parse_name_status_z("").is_empty());
        // A status without a path (truncated output) is dropped, not guessed.
        assert!(parse_name_status_z("M\0").is_empty());
    }

    #[test]
    fn treats_type_changes_as_modified() {
        let files = parse_name_status_z("T\0link\0");
        assert_eq!(files[0].status, Status::Modified);
    }
}
