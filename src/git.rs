use crate::filters::Filters;
use crate::objects::{Entry, Objects};
use anyhow::{bail, ensure, Context, Result};
use std::collections::{BTreeMap, BTreeSet};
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
    /// Changed files with a git filter that was not run, and its name: what it
    /// would have made of the file is not known. They are part of `files` too.
    pub filtered: BTreeMap<String, String>,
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
    // Hooks are commands too. git runs one when it writes an index, even a copy
    // of it, and one when it creates a worktree.
    cmd.args(["-c", "core.hooksPath=/dev/null"]);
    // While git looks into a submodule it may write the index there. See
    // `IndexCopy` for why it must not.
    cmd.env("GIT_OPTIONAL_LOCKS", "0");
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
fn with_paths(mut cmd: Command, paths: &[impl AsRef<[u8]>]) -> Result<Output> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(path.as_ref());
        input.push(0);
    }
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
            let _ = stdin.map(|mut s| s.write_all(&input));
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

/// A repository that git runs in.
#[derive(Debug)]
pub struct Repo {
    pub root: PathBuf,
    index: PathBuf,
    /// It is inside of the one that plumb was started in.
    is_nested: bool,
}

impl Repo {
    /// The repository in a folder of another one. `None` if git does not take
    /// the folder for a repository, for example a submodule that was not
    /// fetched: then it does not look into it either.
    pub fn nested(folder: PathBuf) -> Result<Option<Self>> {
        // A link could lead back to where we are.
        let is_folder = folder.symlink_metadata().is_ok_and(|m| m.is_dir());
        if !is_folder || !folder.join(".git").exists() {
            return Ok(None);
        }
        let mut repo = Repo {
            root: folder,
            index: PathBuf::new(),
            is_nested: true,
        };
        let args = ["rev-parse", "--resolve-git-dir", ".git"];
        let out = repo.git(&args).output().context(NO_GIT)?;
        if !out.status.success() {
            return Ok(None);
        }
        let folder = String::from_utf8_lossy(&out.stdout);
        let folder = folder.trim_end_matches(['\r', '\n']);
        repo.index = repo.root.join(folder).join("index");
        Ok(Some(repo))
    }

    pub fn git(&self, args: &[&str]) -> Command {
        let mut cmd = git(Some(&self.root), args);
        if self.is_nested {
            // git sets these for a hook, and plumb may run in one. They name
            // the outer repository.
            for name in [
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_COMMON_DIR",
                "GIT_DIR",
                "GIT_GRAFT_FILE",
                "GIT_IMPLICIT_WORK_TREE",
                "GIT_INDEX_FILE",
                "GIT_NO_REPLACE_OBJECTS",
                "GIT_OBJECT_DIRECTORY",
                "GIT_PREFIX",
                "GIT_REPLACE_REF_BASE",
                "GIT_SHALLOW_FILE",
                "GIT_WORK_TREE",
            ] {
                cmd.env_remove(name);
            }
        }
        cmd
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>> {
        succeeded(args, self.git(args).output().context(NO_GIT)?)
    }

    /// Everything in the index.
    pub fn entries(&self) -> Result<Vec<IndexEntry>> {
        let listing = self.run(&["ls-files", "-v", "-s", "-z"])?;
        Ok(parse_index_z(&listing))
    }

    /// The value of an attribute for each of these files.
    pub fn attribute(&self, name: &str, files: &[&IndexEntry]) -> Result<Vec<String>> {
        let args = ["check-attr", "-z", "--stdin", name];
        let paths: Vec<&[u8]> = files.iter().map(|file| file.raw.as_slice()).collect();
        let out = succeeded(&args, with_paths(self.git(&args), &paths)?)?;
        let text = String::from_utf8_lossy(&out).into_owned();
        // PATH NUL ATTRIBUTE NUL VALUE NUL ...
        let values: Vec<String> = text
            .split('\0')
            .skip(2)
            .step_by(3)
            .map(String::from)
            .collect();
        ensure!(
            values.len() == files.len(),
            "`git check-attr` has not answered for every file"
        );
        Ok(values)
    }
}

/// A file, or a repository, in the index.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IndexEntry {
    pub path: String,
    /// The path as git has it. `path` is not the same if it is not UTF-8.
    raw: Vec<u8>,
    mode: String,
    pub id: String,
    /// The flag that makes git overlook changes to this file.
    flag: Option<&'static str>,
    /// A merge is not finished, and this is one of its sides.
    is_conflict: bool,
}

impl IndexEntry {
    /// Whether this is a file and not a link or a repository.
    pub fn is_file(&self) -> bool {
        self.mode.starts_with("100") && !self.is_conflict
    }

    pub fn is_repository(&self) -> bool {
        self.mode == REPOSITORY
    }

    /// Where the file is on disk.
    pub fn on_disk(&self, root: &Path) -> PathBuf {
        #[cfg(unix)]
        let path = std::os::unix::ffi::OsStrExt::from_bytes(&self.raw);
        #[cfg(unix)]
        let path: &std::ffi::OsStr = path;
        #[cfg(not(unix))]
        let path = &self.path;
        root.join(path)
    }
}

/// Parses `git ls-files -v -s -z`:
/// `TAG SPACE MODE SPACE ID SPACE STAGE TAB PATH NUL ...`. The tag is `S` for
/// skip-worktree, and lower case for assume-unchanged.
fn parse_index_z(output: &[u8]) -> Vec<IndexEntry> {
    let entry = |record: &[u8]| {
        // Only the first tab is a separator: a path may contain more.
        let tab = record.iter().position(|b| *b == b'\t')?;
        let (info, raw) = (
            std::str::from_utf8(&record[..tab]).ok()?,
            &record[tab + 1..],
        );
        let [tag, mode, id, stage] = info.split(' ').collect::<Vec<_>>()[..] else {
            return None;
        };
        let flag = match tag {
            "S" | "s" => Some(SKIP_WORKTREE),
            _ if tag.starts_with(|c: char| c.is_ascii_lowercase()) => Some(ASSUME_UNCHANGED),
            _ => None,
        };
        Some(IndexEntry {
            path: String::from_utf8_lossy(raw).into_owned(),
            raw: raw.to_vec(),
            mode: mode.to_string(),
            id: id.to_string(),
            flag,
            is_conflict: stage != "0",
        })
    };
    output.split(|b| *b == 0).filter_map(entry).collect()
}

/// Files with an index flag that makes git overlook changes to them.
///
/// A sparse checkout sets `skip-worktree` on every file it leaves out. That
/// hides nothing, so files that are not on disk do not count.
fn flagged<'a>(root: &Path, entries: &'a [IndexEntry]) -> Vec<(&'a IndexEntry, &'static str)> {
    entries
        .iter()
        .filter_map(|entry| Some((entry, entry.flag?)))
        .filter(|(entry, flag)| {
            *flag != SKIP_WORKTREE || entry.on_disk(root).symlink_metadata().is_ok()
        })
        .collect()
}

/// On Windows the temporary folder already belongs to one user.
#[cfg(windows)]
pub fn private_folder() -> std::fs::DirBuilder {
    std::fs::DirBuilder::new()
}

#[cfg(unix)]
pub fn private_folder() -> std::fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = std::fs::DirBuilder::new();
    builder.mode(0o700);
    builder
}

/// A temporary copy of the index that git works with in place of the user's
/// own, without the filters in `off`.
///
/// git writes into the index which files it has found unchanged. Without the
/// filters that can be another answer than with them, and `git status` would
/// believe it from then on. So the user's own index stays as it is.
pub struct IndexCopy<'a> {
    repo: &'a Repo,
    off: &'a [String],
    folder: PathBuf,
}

impl<'a> IndexCopy<'a> {
    /// In the copy, `flagged` files have no flag that hides changes. git looks
    /// into `unsure` files even if their size and time say that they have not
    /// changed.
    pub fn new(
        repo: &'a Repo,
        flagged: &[&IndexEntry],
        unsure: &[IndexEntry],
        off: &'a [String],
    ) -> Result<Self> {
        const FAILED: &str = "cannot read the git index";
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = format!("plumb-index-{}-{unique}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        // This fails if there is something already.
        private_folder()
            .create(&folder)
            .with_context(|| format!("cannot create {}", folder.display()))?;
        let copy = IndexCopy { repo, off, folder };

        let bytes = match std::fs::read(&repo.index) {
            Ok(bytes) => bytes,
            // Nothing was ever added. git makes the same of a copy that is not
            // there, but an empty one would be an error.
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(copy),
            Err(e) => return Err(e).context(FAILED),
        };
        let time = std::fs::metadata(&repo.index)
            .and_then(|m| m.modified())
            .context(FAILED)?;
        // A file that is as new as the index can have been changed right after
        // the index was written, so git looks into it. With a newer index it
        // would not.
        std::fs::File::create_new(copy.file())
            .and_then(|mut file| {
                file.write_all(&bytes)?;
                file.set_modified(time)
            })
            .context("cannot copy the git index")?;

        if !unsure.is_empty() {
            // A new entry has no size and no time yet.
            let lines: Vec<Vec<u8>> = unsure
                .iter()
                .map(|e| [format!("{} {} 0\t", e.mode, e.id).as_bytes(), &e.raw].concat())
                .collect();
            let lines: Vec<&[u8]> = lines.iter().map(Vec::as_slice).collect();
            copy.update(&["-z", "--index-info"], &lines)?;
        }
        if !flagged.is_empty() {
            // Both flags can be set on one file, and git clears one per call.
            let paths: Vec<&[u8]> = flagged.iter().map(|e| e.raw.as_slice()).collect();
            for option in ["--no-assume-unchanged", "--no-skip-worktree"] {
                copy.update(&["-z", option, "--stdin"], &paths)?;
            }
        }
        Ok(copy)
    }

    fn update(&self, args: &[&str], input: &[&[u8]]) -> Result<()> {
        // With this setting git would set the flag on what it writes.
        let command = ["-c", "core.ignoreStat=false", "update-index"];
        let args = [&command, args].concat();
        succeeded(&args, with_paths(self.git(&args), input)?)?;
        Ok(())
    }

    fn git(&self, args: &[&str]) -> Command {
        let off = self.off.iter().map(String::as_str);
        let args: Vec<&str> = off.chain(args.iter().copied()).collect();
        let mut cmd = self.repo.git(&args);
        cmd.env("GIT_INDEX_FILE", self.file());
        cmd
    }

    fn file(&self) -> PathBuf {
        self.folder.join("index")
    }

    /// The output of a git command.
    pub fn run(&self, args: &[&str]) -> Result<String> {
        let out = succeeded(args, self.git(args).output().context(NO_GIT)?)?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }
}

impl Drop for IndexCopy<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.folder);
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

    let mut repo = Repo {
        root: root.clone(),
        index: PathBuf::new(),
        is_nested: false,
    };

    // Starting a process is slow on some systems, so questions that do not
    // depend on each other are asked at the same time.
    let (merge_base, head, index, untracked, ignored) = std::thread::scope(|scope| {
        let head = scope.spawn(|| run_git(Some(r), &["rev-parse", "HEAD", "--git-path", "index"]));
        let index = scope.spawn(|| {
            let (entries, filters) = std::thread::scope(|scope| {
                let filters = scope.spawn(|| Filters::of(&repo));
                (repo.entries(), result_of(filters))
            });
            let (entries, filters) = (entries?, filters?);
            let filtered = filters.files(&repo, &entries)?;
            anyhow::Ok((entries, filters, filtered))
        });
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
            result_of(index),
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
    let head = head?;
    let (head, path) = head.split_once('\n').context("git names no index")?;
    let head = head.trim().to_string();
    repo.index = r.join(path.trim_end_matches(['\r', '\n']));
    let (entries, mut filters, filtered) = index?;
    let nested = filters.add_nested(&repo, &entries)?;
    let off = filters.off()?;

    let (changed, objects) = std::thread::scope(|scope| {
        let objects = scope.spawn(|| Objects::new(r, &merge_base));
        let changed = tracked_changes(&repo, &merge_base, &entries, &filtered.unsure, &off);
        (changed, result_of(objects))
    });
    let explain = |e| explain_partial_clone(r, e);
    let objects = objects.map_err(explain);
    let (raw, hidden) = changed.map_err(explain)?;
    let objects = objects?;

    let mut files = Vec::new();
    let mut looked_at = BTreeSet::new();
    let mut dirty = BTreeSet::new();
    for Raw { file, state } in raw {
        looked_at.insert(file.path.clone());
        match state {
            // Without filters there is nothing that could explain it away.
            State::SameCommit if !off.is_empty() => {
                dirty.insert(file.path);
            }
            State::OnDisk if filtered.is_same_as_base(&file.path, &objects)? => {}
            _ => files.push(file),
        }
    }
    let modified = |path: &str, repository: bool| ChangedFile {
        status: Status::Modified,
        path: path.to_string(),
        repository,
    };
    for inner in &nested {
        let is_dirty = dirty.remove(&inner.path);
        // git has found another commit there.
        if looked_at.contains(&inner.path) && !is_dirty {
            continue;
        }
        if filters.nested_is_changed(inner, is_dirty, &off)? {
            files.push(modified(&inner.path, true));
        }
    }
    files.extend(dirty.iter().map(|path| modified(path, true)));
    // With a filter the file on disk can be the old one and a commit can have
    // another one all the same.
    for path in filtered.changed_in_git(&objects) {
        if !looked_at.contains(path) {
            files.push(modified(path, false));
        }
    }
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
        filtered: filtered.unknown,
        ignored: ignored?,
        objects,
    })
}

/// What a thread came to. A panic in it goes on in this thread.
fn result_of<T>(thread: std::thread::ScopedJoinHandle<'_, T>) -> T {
    thread
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// Changed files that git tracks, and those of them that `git status` does
/// not show. `unsure` and `off` are for [`IndexCopy`].
fn tracked_changes(
    repo: &Repo,
    merge_base: &str,
    entries: &[IndexEntry],
    unsure: &[IndexEntry],
    off: &[String],
) -> Result<(Vec<Raw>, BTreeMap<String, &'static str>)> {
    let options = [
        // Without it git names files that only have another time.
        "-c",
        "diff.autoRefreshIndex=true",
        "diff",
        "--raw",
        "-z",
        "--no-renames",
        // Without it the settings in `.gitmodules` decide whether a changed
        // submodule is shown.
        "--ignore-submodules=none",
    ];
    let flagged = flagged(&repo.root, entries);
    let files: Vec<&IndexEntry> = flagged.iter().map(|(entry, _)| *entry).collect();
    let index = IndexCopy::new(repo, &files, unsure, off)?;
    let mut hidden = BTreeMap::new();
    if !flagged.is_empty() {
        // Without a commit git compares with the index: what differs here
        // and has a flag is what `git status` keeps quiet about.
        let flags: BTreeMap<&str, &'static str> = flagged
            .iter()
            .map(|(entry, flag)| (entry.path.as_str(), *flag))
            .collect();
        for Raw { file, .. } in parse_raw_z(&index.run(&options)?) {
            if let Some(flag) = flags.get(file.path.as_str()) {
                hidden.insert(file.path, *flag);
            }
        }
    }
    let changed = index.run(&[&options[..], &[merge_base]].concat())?;
    Ok((parse_raw_z(&changed), hidden))
}

/// What git says about the new version of a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Known,
    /// The file on disk is not the one in the index, by its content alone.
    OnDisk,
    /// A nested repository at the same commit, but something in it differs.
    SameCommit,
}

#[derive(Debug)]
struct Raw {
    file: ChangedFile,
    state: State,
}

/// Mode of a submodule or another nested repository.
const REPOSITORY: &str = "160000";

/// Parses `git diff --raw -z --no-renames`:
/// `:OLD_MODE NEW_MODE OLD_ID NEW_ID STATUS NUL PATH NUL ...`.
fn parse_raw_z(output: &str) -> Vec<Raw> {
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
        let repository = fields.get(1) == Some(&REPOSITORY);
        let state = match fields[..] {
            [old_mode, mode, ..] if old_mode.strip_prefix(':') != Some(mode) => State::Known,
            [_, _, old, new, _] if repository && old == new => State::SameCommit,
            [_, _, _, new, _] if !repository && new.bytes().all(|b| b == b'0') => State::OnDisk,
            _ => State::Known,
        };
        let file = ChangedFile {
            status,
            path: path.to_string(),
            repository,
        };
        files.push(Raw { file, state });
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
        let raw = parse_raw_z(
            ":000000 100644 0000000 1111111 A\0src/new.ts\0\
             :100644 100755 1111111 0000000 M\0package.json\0\
             :100644 000000 1111111 0000000 D\0old file.ts\0\
             :000000 160000 0000000 1111111 A\0sub\0\
             :100644 160000 1111111 2222222 T\0was a file\0\
             :160000 000000 1111111 0000000 D\0old sub\0\
             :100644 100644 1111111 0000000 M\0on disk\0\
             :100644 100644 1111111 2222222 M\0staged\0\
             :160000 160000 1111111 1111111 M\0dirty\0\
             :160000 160000 1111111 0000000 M\0other commit\0",
        );
        let of = |state: State| -> Vec<&str> {
            let raw = raw.iter().filter(|raw| raw.state == state);
            raw.map(|raw| raw.file.path.as_str()).collect()
        };
        assert_eq!(of(State::OnDisk), ["on disk"]);
        assert_eq!(of(State::SameCommit), ["dirty"]);
        let files: Vec<&ChangedFile> = raw.iter().map(|raw| &raw.file).collect();
        let folders: Vec<_> = files.iter().filter_map(|f| f.folder()).collect();
        assert_eq!(folders, ["sub/", "was a file/", "dirty/", "other commit/"]);
        assert_eq!(files.len(), 10);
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
    fn parses_the_index() {
        let entries = parse_index_z(
            b"H 100644 1 0\ta.cs\0h 100644 1 0\tb c.cs\0S 100644 1 0\td.cs\0\
             s 100644 1 0\te.cs\0M 100644 1 2\tf.cs\0H 160000 1 0\tsub\tone\0",
        );
        let want = [
            ("b c.cs", ASSUME_UNCHANGED),
            ("d.cs", SKIP_WORKTREE),
            ("e.cs", SKIP_WORKTREE),
        ];
        let flags = entries
            .iter()
            .filter_map(|e| Some((e.path.as_str(), e.flag?)));
        assert_eq!(flags.collect::<Vec<_>>(), want);
        let of = |is: fn(&IndexEntry) -> bool| -> Vec<&str> {
            let some = entries.iter().filter(|e| is(e));
            some.map(|e| e.path.as_str()).collect()
        };
        assert_eq!(of(IndexEntry::is_repository), ["sub\tone"]);
        assert_eq!(of(|e| !e.is_file()), ["f.cs", "sub\tone"]);
        assert!(parse_index_z(b"").is_empty());
        let odd = parse_index_z(b"H 100644 1 0\ta\xE9.cs\0");
        assert_eq!(
            (odd[0].path.as_str(), &odd[0].raw[..]),
            ("a\u{FFFD}.cs", &b"a\xE9.cs"[..])
        );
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
        assert_eq!(files[0].file.status, Status::Modified);
    }
}
