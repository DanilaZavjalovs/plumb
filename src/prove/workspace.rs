//! Temporary git worktrees with the state to be tested. The user's working
//! copy and index are only read.

use crate::git::{git, ChangeSet, ChangedFile, Status, NO_GIT};
use anyhow::{bail, ensure, Context, Result};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A folder of its own in the system's temporary folder. It is outside the
/// repository, so a build cannot pick up files of the user's working copy
/// from the folders above. Dropping it removes it and its worktrees.
pub struct Workspace<'a> {
    root: &'a Path,
    folder: PathBuf,
    worktrees: Vec<PathBuf>,
}

impl<'a> Workspace<'a> {
    pub fn new(root: &'a Path) -> Result<Self> {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let name = format!("plumb-prove-{}-{unique}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let context = || format!("cannot create {}", folder.display());
        // Fails if there is anything with this name.
        private_folder().create(&folder).with_context(context)?;
        let workspace = Workspace {
            root,
            folder: folder.clone(),
            worktrees: Vec::new(),
        };
        workspace.folder("no-hooks")?;
        Ok(workspace)
    }

    /// Creates an empty folder.
    pub fn folder(&self, name: &str) -> Result<PathBuf> {
        let path = self.folder.join(name);
        fs::create_dir(&path).with_context(|| format!("cannot create {}", path.display()))?;
        Ok(path)
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn git(&self, args: &[&str]) -> Result<()> {
        // `git worktree add` runs the hook `post-checkout`, which is code.
        let hooks = format!("core.hooksPath={}", self.folder.join("no-hooks").display());
        let options = ["-c", &hooks, "-c", "core.fsmonitor=false"];
        let mut cmd = git(Some(self.root), &[&options, args].concat());
        // In a git hook this names the user's index, and `worktree add` would
        // write to it.
        cmd.env_remove("GIT_INDEX_FILE");
        let out = cmd.output().context(NO_GIT)?;
        ensure!(
            out.status.success(),
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
        Ok(())
    }

    /// The merge-base commit with some of the changes on top of it.
    pub fn worktree(
        &mut self,
        name: &str,
        changes: &ChangeSet,
        files: &[&ChangedFile],
    ) -> Result<PathBuf> {
        let path = self.folder.join(name);
        let text = path
            .to_str()
            .context("the temporary folder has no valid name")?;
        // Before the call: it can fail halfway.
        self.worktrees.push(path.clone());
        let args = ["-c", "submodule.recurse=false", "worktree", "add"];
        self.git(
            &[
                &args[..],
                &["--quiet", "--detach", text, &changes.merge_base],
            ]
            .concat(),
        )
        .map_err(|e| crate::git::explain_partial_clone(self.root, e))?;

        // A folder can take the place of a file and the other way round.
        let deleted = |f: &&&ChangedFile| f.status == Status::Deleted;
        for file in files.iter().filter(deleted) {
            remove(&path, &file.path)?;
        }
        for file in files.iter().filter(|f| !deleted(f)) {
            copy(changes, &file.path, &path)?;
        }
        Ok(path)
    }

    /// Removes a worktree before the end, to free the space.
    pub fn remove(&mut self, path: &Path) {
        self.worktrees.retain(|p| p != path);
        self.discard(path);
    }

    fn discard(&self, path: &Path) {
        delete(path);
        // git forgets a worktree whose folder is gone. `git worktree prune`
        // would do that to all such worktrees, also to those of the user on a
        // disk that is not there right now.
        if let Some(path) = path.to_str() {
            let args = ["worktree", "remove", "--force", path];
            // It fails if git did not get as far as creating it.
            let _ = self.git(&args);
        }
    }
}

/// On Windows the temporary folder already belongs to one user.
#[cfg(windows)]
fn private_folder() -> fs::DirBuilder {
    fs::DirBuilder::new()
}

#[cfg(unix)]
fn private_folder() -> fs::DirBuilder {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    builder
}

impl Drop for Workspace<'_> {
    fn drop(&mut self) {
        for path in std::mem::take(&mut self.worktrees) {
            self.discard(&path);
        }
        delete(&self.folder);
    }
}

/// Deletes a folder. On Windows a file can stay open for a moment after its
/// process has ended, or because a virus scanner looks at it.
fn delete(path: &Path) {
    let mut result = Ok(());
    for attempt in 0..8 {
        std::thread::sleep(Duration::from_millis(attempt * 100));
        result = fs::remove_dir_all(path);
        match &result {
            Err(e) if e.kind() != ErrorKind::NotFound => {}
            _ => return,
        }
    }
    if let Err(e) = result {
        eprintln!("plumb: warning: cannot remove {}: {e}", path.display());
    }
}

/// Makes sure that `path` does not lead out of the worktree: the base commit
/// can have a link where the change has a folder.
fn target(worktree: &Path, path: &str) -> Result<PathBuf> {
    let target = worktree.join(path);
    let parents = target.ancestors().skip(1);
    for parent in parents.take_while(|p| *p != worktree) {
        if fs::symlink_metadata(parent).is_ok_and(|m| m.is_symlink()) {
            bail!("cannot place {path:?}: a folder above it is a link at the base commit");
        }
    }
    Ok(target)
}

fn remove(worktree: &Path, path: &str) -> Result<()> {
    let target = target(worktree, path)?;
    match fs::remove_file(&target) {
        // In a sparse checkout it was never there.
        Err(e) if e.kind() != ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("cannot remove {path:?}"))
        }
        _ => {}
    }
    // git knows no empty folders.
    for parent in target.ancestors().skip(1).take_while(|p| *p != worktree) {
        if fs::remove_dir(parent).is_err() {
            break;
        }
    }
    Ok(())
}

/// Copies a changed file as it is now, with its mode; a link stays a link.
fn copy(changes: &ChangeSet, path: &str, worktree: &Path) -> Result<()> {
    let context = || format!("cannot copy {path:?}");
    let source = changes.root.join(path);
    let target = target(worktree, path)?;
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent).with_context(context)?;
    }
    if fs::symlink_metadata(&target).is_ok() {
        // Writing to an existing link would change what it leads to.
        fs::remove_file(&target).with_context(context)?;
    }
    match fs::symlink_metadata(&source) {
        Ok(meta) if meta.is_symlink() => {
            let leads_to = fs::read_link(&source).with_context(context)?;
            link(&leads_to, &target, &source).with_context(context)
        }
        Ok(meta) if meta.is_file() => {
            fs::copy(&source, &target).with_context(context)?;
            Ok(())
        }
        Ok(_) => bail!("cannot copy {path:?}: it is not a file"),
        // Not on disk in a sparse checkout; then the index has it.
        Err(_) => match changes.bytes_new(path)? {
            Some(bytes) => fs::write(&target, bytes).with_context(context),
            None => bail!("cannot copy {path:?}: it is not there"),
        },
    }
}

#[cfg(unix)]
fn link(leads_to: &Path, at: &Path, _: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(leads_to, at)
}

#[cfg(windows)]
fn link(leads_to: &Path, at: &Path, source: &Path) -> std::io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    match source.is_dir() {
        true => symlink_dir(leads_to, at),
        false => symlink_file(leads_to, at),
    }
}
