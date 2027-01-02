use crate::objects::{Entry, Objects};
use anyhow::{bail, Context, Result};
use std::collections::BTreeMap;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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
    /// Not a file but a folder that is a git repository of its own: a
    /// submodule or a clone. git does not say what changed in it. Its path
    /// ends with `/` only while it is untracked, see [`Self::folder`].
    pub repository: bool,
}

impl ChangedFile {
    /// The path of a nested repository, always with a `/` at the end.
    pub fn folder(&self) -> Option<String> {
        self.repository
            .then(|| format!("{}/", self.path.trim_end_matches('/')))
    }
}

#[derive(Debug, Default)]
pub struct ChangeSet {
    pub root: PathBuf,
    /// Commit the changes are measured from (merge-base of base ref and HEAD).
    pub merge_base: String,
    pub head: String,
    pub files: Vec<ChangedFile>,
    /// Changed files that `git status` does not show, with the index flag
    /// that hides them. They are part of `files` too.
    pub hidden: BTreeMap<String, &'static str>,
    /// Ignored files, sorted. A directory that is ignored as a whole is one
    /// entry with a trailing `/`; what is in it is not listed.
    pub ignored: Vec<String>,
    /// Access to the versions of files that git has.
    pub objects: Objects,
}

impl ChangeSet {
    /// Current content of a changed text file (see [`decode`]).
    ///
    /// Normally that is the file in the working tree. A sparse checkout
    /// leaves files out, then it is the version in the index. `None` if there
    /// is neither, for example for a symbolic link that leads nowhere.
    pub fn read_new(&self, path: &str) -> Result<Option<String>> {
        Ok(self.bytes_new(path)?.map(|bytes| decode(&bytes)))
    }

    /// Like [`Self::read_new`], but exactly what is in the file.
    pub fn bytes_new(&self, path: &str) -> Result<Option<Vec<u8>>> {
        // The real name was lost when the output of git became text. A file
        // with exactly this name, if there is one, would be a different one.
        if path.contains(char::REPLACEMENT_CHARACTER) {
            bail!("cannot read {path:?}: its name is not valid UTF-8");
        }
        match std::fs::read(self.root.join(path)) {
            Ok(bytes) => Ok(Some(bytes)),
            // A name that the file system does not allow is not there either.
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidFilename) => {
                self.read(self.objects.index(&self.root)?.get(path), path)
            }
            Err(e) => Err(e).with_context(|| format!("cannot read {path:?}")),
        }
    }

    /// Content of a text file (see [`decode`]) at the merge-base commit.
    ///
    /// Only "the path is not in that commit" gives `None`. Any other failure
    /// (bad revision, damaged repository) is an error, so a broken checkout
    /// can never be mistaken for "no policy at the base commit".
    pub fn read_old(&self, path: &str) -> Result<Option<String>> {
        Ok(self.bytes_old(path)?.map(|bytes| decode(&bytes)))
    }

    /// Like [`Self::read_old`], but exactly what is in the file.
    pub fn bytes_old(&self, path: &str) -> Result<Option<Vec<u8>>> {
        self.read(self.objects.base().get(path), path)
    }

    /// Path of every file at the merge-base commit.
    pub fn files_at_base(&self) -> impl Iterator<Item = &str> {
        self.objects.base().keys().map(String::as_str)
    }

    fn read(&self, entry: Option<&Entry>, path: &str) -> Result<Option<Vec<u8>>> {
        match entry {
            None => Ok(None),
            Some(Entry::Conflict) => {
                bail!("cannot read {path:?}: it has an unresolved merge conflict")
            }
            Some(Entry::File(id)) => {
                let bytes = self
                    .objects
                    .read(&self.root, id)
                    .with_context(|| format!("cannot read {path:?} from git"))
                    .map_err(|e| explain_partial_clone(&self.root, e))?;
                Ok(Some(bytes))
            }
        }
    }
}

/// Text of a file: UTF-16 if it starts with that byte order mark, otherwise
/// UTF-8. Invalid sequences are replaced, so this is for text files only.
pub fn decode(bytes: &[u8]) -> String {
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

pub fn run_git(dir: Option<&Path>, args: &[&str]) -> Result<String> {
    let out = git(dir, args).output().context(NO_GIT)?;
    Ok(String::from_utf8_lossy(&succeeded(args, out)?).into_owned())
}

pub const NO_GIT: &str = "failed to run `git` (is it installed and on PATH?)";

pub fn git(dir: Option<&Path>, args: &[&str]) -> Command {
    let mut cmd = Command::new("git");
    cmd.args(["-c", "core.quotePath=false"]);
    // This setting can name a command that git asks which files have changed.
    // plumb runs no code of the project, and the command could hide a change.
    // git hands the value on to the git that looks into a submodule. Before
    // 2.36 `false` was the name of a command too; an empty value has always
    // meant "none".
    cmd.args(["-c", "core.fsmonitor="]);
    // In a partial clone git downloads objects when it needs them. plumb must
    // not use the network, and a missing object must be an error. The first
    // variable is known to git 2.45.0 and to the fixes 2.39.4, 2.43.4 and
    // 2.44.1. Older versions still start a download, so the second one allows
    // no protocol for it: an empty list, written so that it is not empty text.
    cmd.env("GIT_NO_LAZY_FETCH", "1");
    cmd.env("GIT_ALLOW_PROTOCOL", ":");
    if let Some(d) = dir {
        cmd.arg("-C").arg(d);
    }
    cmd.args(args);
    cmd
}

/// Adds to an error about git objects what to do if this is a partial clone.
pub fn explain_partial_clone(root: &Path, error: anyhow::Error) -> anyhow::Error {
    let settings = r"^(extensions\.partialclone|remote\..*\.promisor)$";
    // `git config` fails if there is no such setting.
    match run_git(Some(root), &["config", "--get-regexp", settings]) {
        Err(_) => error,
        Ok(_) => anyhow::anyhow!(
            "{error:#}\nhint: this is a partial clone, and plumb does not let git download what is missing. \
             Get everything with `git fetch --refetch --no-filter` (git 2.36 or newer), \
             or clone again without `--filter`"
        ),
    }
}

fn succeeded(args: &[&str], out: Output) -> Result<Vec<u8>> {
    if !out.status.success() {
        bail!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(out.stdout)
}

/// Runs a git command that reads NUL-separated paths from its standard input.
fn with_paths(mut cmd: Command, paths: &[&str]) -> Result<Output> {
    let input: String = paths.iter().map(|p| format!("{p}\0")).collect();
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context(NO_GIT)?;
    let stdin = child.stdin.take();
    // git may answer before it has read everything. Writing from a second
    // thread keeps both pipes moving.
    std::thread::scope(|scope| {
        scope.spawn(move || {
            // If git stops early, its exit code tells; ignore the broken pipe.
            let _ = stdin.map(|mut s| s.write_all(input.as_bytes()));
        });
        child.wait_with_output()
    })
    .context("cannot read the output of `git`")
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

const ASSUME_UNCHANGED: &str = "assume-unchanged";
const SKIP_WORKTREE: &str = "skip-worktree";

/// Files with an index flag that makes git overlook changes to them.
///
/// A sparse checkout sets `skip-worktree` on every file it leaves out. That
/// hides nothing, so files that are not on disk do not count.
fn flagged_files(root: &Path) -> Result<Vec<(String, &'static str)>> {
    let listing = run_git(Some(root), &["ls-files", "-v", "-z"])?;
    Ok(parse_flags_z(&listing)
        .into_iter()
        .filter(|(path, flag)| {
            *flag != SKIP_WORKTREE || std::fs::symlink_metadata(root.join(path)).is_ok()
        })
        .collect())
}

/// Parses `git ls-files -v -z`: `TAG SPACE PATH NUL ...`. The tag is `S` for
/// skip-worktree, and lower case for assume-unchanged.
fn parse_flags_z(output: &str) -> Vec<(String, &'static str)> {
    output
        .split('\0')
        .filter_map(|entry| entry.split_once(' '))
        .filter_map(|(tag, path)| match tag {
            "S" | "s" => Some((path.to_string(), SKIP_WORKTREE)),
            _ if tag.starts_with(|c: char| c.is_ascii_lowercase()) => {
                Some((path.to_string(), ASSUME_UNCHANGED))
            }
            _ => None,
        })
        .collect()
}

/// A temporary copy of the index without the flags found by
/// [`flagged_files`], so that git compares those files as well. The user's
/// own index stays as it is.
struct PlainIndex(PathBuf);

impl PlainIndex {
    fn new(root: &Path, flagged: &[(String, &'static str)]) -> Result<Self> {
        let index = run_git(Some(root), &["rev-parse", "--git-path", "index"])?;
        let bytes = std::fs::read(root.join(index.trim_end_matches(['\r', '\n'])))
            .context("cannot read the git index")?;

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = format!("plumb-index-{}-{unique}", std::process::id());
        let path = std::env::temp_dir().join(name);
        // `create_new` never writes to a file or link that is already there.
        let mut file = std::fs::File::create_new(&path)
            .with_context(|| format!("cannot create {}", path.display()))?;
        let copy = PlainIndex(path);
        file.write_all(&bytes)
            .context("cannot copy the git index")?;
        drop(file);

        // Both flags can be set on one file, and git clears one per call.
        let paths: Vec<&str> = flagged.iter().map(|(p, _)| p.as_str()).collect();
        for option in ["--no-assume-unchanged", "--no-skip-worktree"] {
            let args = ["update-index", "-z", option, "--stdin"];
            succeeded(&args, with_paths(copy.git(root, &args), &paths)?)?;
        }
        Ok(copy)
    }

    fn git(&self, root: &Path, args: &[&str]) -> Command {
        let mut cmd = git(Some(root), args);
        cmd.env("GIT_INDEX_FILE", &self.0);
        cmd
    }
}

impl Drop for PlainIndex {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Ignored files and directories, see [`ChangeSet::ignored`]. git does not
/// descend into ignored directories here, so `node_modules` costs nothing.
fn ignored_files(root: &Path) -> Result<Vec<String>> {
    let listing = run_git(
        Some(root),
        &[
            "ls-files",
            "-z",
            "--others",
            "--ignored",
            "--exclude-standard",
            "--directory",
        ],
    )?;
    let mut all: Vec<String> = listing
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    all.sort();
    // A directory that only holds ignored files is listed together with its
    // content, which sorts right behind it; the content says more.
    let mut out: Vec<String> = Vec::new();
    for path in all {
        if out
            .last()
            .is_some_and(|d| d.ends_with('/') && path.starts_with(d.as_str()))
        {
            out.pop();
        }
        out.push(path);
    }
    Ok(out)
}

/// The rule that makes git ignore a path.
#[derive(Debug, PartialEq, Eq)]
pub struct IgnoreRule {
    /// The file with the rule, as git names it: relative to the root for a
    /// `.gitignore`, possibly absolute for a personal file.
    pub source: String,
    pub line: String,
    pub pattern: String,
}

/// For each path the rule that ignores it, if git names one.
pub fn ignore_rules(root: &Path, paths: &[&str]) -> Result<BTreeMap<String, IgnoreRule>> {
    if paths.is_empty() {
        return Ok(BTreeMap::new());
    }
    let args = ["check-ignore", "-v", "-z", "--stdin"];
    let out = with_paths(git(Some(root), &args), paths)?;
    // Exit code 1 only means that none of the paths is ignored.
    if out.status.code() == Some(1) {
        return Ok(BTreeMap::new());
    }
    let text = String::from_utf8_lossy(&succeeded(&args, out)?).into_owned();
    let fields: Vec<&str> = text.split('\0').collect();
    let (records, _) = fields.as_chunks::<4>();
    Ok(records
        .iter()
        .map(|[source, line, pattern, path]| {
            let rule = IgnoreRule {
                source: source.to_string(),
                line: line.to_string(),
                pattern: pattern.to_string(),
            };
            (path.to_string(), rule)
        })
        .collect())
}

/// Changes between `merge-base(base, HEAD)` and the working tree,
/// including staged, unstaged and untracked files. This is what an agent
/// has produced so far, whether or not it has committed.
pub fn collect_changes(base: &str) -> Result<ChangeSet> {
    let root = repo_root()?;
    let r = root.as_path();

    // Starting a process is slow on some systems, so questions that do not
    // depend on each other are asked at the same time. `git diff` may update
    // the index; it waits until the others have read it.
    let (merge_base, head, flagged, untracked, ignored) = std::thread::scope(|scope| {
        let head = scope.spawn(|| run_git(Some(r), &["rev-parse", "HEAD"]));
        let flagged = scope.spawn(|| flagged_files(r));
        let untracked = scope.spawn(|| {
            // `-z` keeps unusual file names (tabs, newlines) intact.
            let args = ["ls-files", "-z", "--others", "--exclude-standard"];
            run_git(Some(r), &args)
        });
        let ignored = scope.spawn(|| ignored_files(r));
        let merge_base = run_git(Some(r), &["merge-base", base, "HEAD"]);
        (
            merge_base,
            result_of(head),
            result_of(flagged),
            result_of(untracked),
            result_of(ignored),
        )
    });
    let merge_base = merge_base
        .with_context(|| {
            format!("cannot find a merge base with `{base}` (does it exist? try --base <ref>)")
        })?
        .trim()
        .to_string();
    let head = head?.trim().to_string();

    let (changed, objects) = std::thread::scope(|scope| {
        let objects = scope.spawn(|| Objects::new(r, &merge_base));
        let changed = flagged.and_then(|flagged| tracked_changes(r, &merge_base, flagged));
        (changed, result_of(objects))
    });
    let explain = |e| explain_partial_clone(r, e);
    let objects = objects.map_err(explain);
    let (mut files, hidden) = changed.map_err(explain)?;
    files.extend(
        untracked?
            .split('\0')
            .filter(|p| !p.is_empty())
            .map(|p| ChangedFile {
                status: Status::Added,
                path: p.to_string(),
                // git names a folder only if it does not look inside.
                repository: p.ends_with('/'),
            }),
    );

    Ok(ChangeSet {
        root,
        merge_base,
        head,
        files,
        hidden,
        ignored: ignored?,
        objects: objects?,
    })
}

/// What a thread came to. A panic in it goes on in this thread.
fn result_of<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Changed files that git tracks, and those of them that `git status` does
/// not show. `flagged` are the files with an index flag that can hide them.
fn tracked_changes(
    r: &Path,
    merge_base: &str,
    flagged: Vec<(String, &'static str)>,
) -> Result<(Vec<ChangedFile>, BTreeMap<String, &'static str>)> {
    // Without `--ignore-submodules=none` the settings in `.gitmodules` decide
    // whether a changed submodule is shown.
    let options = [
        "diff",
        "--raw",
        "-z",
        "--no-renames",
        "--ignore-submodules=none",
    ];
    let diff_args = [&options[..], &[merge_base]].concat();
    let mut hidden = BTreeMap::new();
    let diff = if flagged.is_empty() {
        run_git(Some(r), &diff_args)?
    } else {
        let index = PlainIndex::new(r, &flagged)?;
        let run = |args: &[&str]| -> Result<String> {
            let out = index.git(r, args).output().context(NO_GIT)?;
            Ok(String::from_utf8_lossy(&succeeded(args, out)?).into_owned())
        };
        // Without a commit git compares with the index: what differs here
        // and has a flag is what `git status` keeps quiet about.
        let unstaged = run(&options)?;
        let flags: BTreeMap<String, &'static str> = flagged.into_iter().collect();
        for file in parse_raw_z(&unstaged) {
            if let Some(flag) = flags.get(&file.path) {
                hidden.insert(file.path, *flag);
            }
        }
        run(&diff_args)?
    };
    Ok((parse_raw_z(&diff), hidden))
}

/// Mode of a submodule or another nested repository.
const REPOSITORY: &str = "160000";

/// Parses `git diff --raw -z --no-renames`:
/// `:OLD_MODE NEW_MODE OLD_ID NEW_ID STATUS NUL PATH NUL ...`.
fn parse_raw_z(output: &str) -> Vec<ChangedFile> {
    let mut parts = output.split('\0');
    let mut files = Vec::new();
    while let Some(info) = parts.next() {
        if info.is_empty() {
            continue;
        }
        // The empty string after the final NUL is not a path.
        let Some(path) = parts.next().filter(|p| !p.is_empty()) else {
            break;
        };
        let fields: Vec<&str> = info.split(' ').collect();
        let status = match fields.last().and_then(|code| code.chars().next()) {
            Some('A') => Status::Added,
            Some('D') => Status::Deleted,
            _ => Status::Modified,
        };
        files.push(ChangedFile {
            status,
            path: path.to_string(),
            repository: fields.get(1) == Some(&REPOSITORY),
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
    fn parses_raw_z() {
        let files = parse_raw_z(
            ":000000 100644 0000000 1111111 A\0src/new.ts\0\
             :100644 100755 1111111 0000000 M\0package.json\0\
             :100644 000000 1111111 0000000 D\0old file.ts\0\
             :000000 160000 0000000 1111111 A\0sub\0\
             :100644 160000 1111111 2222222 T\0was a file\0\
             :160000 000000 1111111 0000000 D\0old sub\0",
        );
        let folders: Vec<_> = files.iter().filter_map(|f| f.folder()).collect();
        assert_eq!(folders, ["sub/", "was a file/"]);
        assert_eq!(files.len(), 6);
        assert_eq!(files[0].status, Status::Added);
        assert_eq!(files[1].path, "package.json");
        assert_eq!(files[1].status, Status::Modified);
        assert_eq!(files[2].status, Status::Deleted);
        assert_eq!(files[2].path, "old file.ts");
    }

    #[test]
    fn parses_empty_and_truncated_output() {
        assert!(parse_raw_z("").is_empty());
        // A status without a path (truncated output) is dropped, not guessed.
        assert!(parse_raw_z(":100644 100644 1111111 0000000 M\0").is_empty());
    }

    #[test]
    fn parses_index_flags() {
        let got = parse_flags_z("H a.cs\0h b c.cs\0S d.cs\0s e.cs\0M f.cs\0");
        let want = [
            ("b c.cs", ASSUME_UNCHANGED),
            ("d.cs", SKIP_WORKTREE),
            ("e.cs", SKIP_WORKTREE),
        ];
        let got: Vec<_> = got.iter().map(|(p, f)| (p.as_str(), *f)).collect();
        assert_eq!(got, want);
        assert!(parse_flags_z("").is_empty());
    }

    #[test]
    fn a_file_is_not_taken_for_one_whose_name_was_lost() {
        let dir = tempfile::tempdir().unwrap();
        // What the name `a\xE9.csproj` looks like once it is text.
        let look_alike = "a\u{FFFD}.csproj";
        std::fs::write(dir.path().join(look_alike), "<Project />").unwrap();
        let changes = ChangeSet {
            root: dir.path().to_path_buf(),
            ..Default::default()
        };
        assert!(changes.read_new(look_alike).is_err());
    }

    #[test]
    fn an_unreadable_file_is_an_error_not_an_absent_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("App.csproj")).unwrap();
        let changes = ChangeSet {
            root: dir.path().to_path_buf(),
            ..Default::default()
        };
        assert!(changes.read_new("App.csproj").is_err());
    }

    #[test]
    fn treats_type_changes_as_modified() {
        let files = parse_raw_z(":100644 120000 1111111 2222222 T\0link\0");
        assert_eq!(files[0].status, Status::Modified);
    }
}
