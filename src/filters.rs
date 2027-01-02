//! Filters of git, such as the one of Git LFS.
//!
//! A filter is a command in the configuration of a repository. `.gitattributes`
//! assigns it to files, and git runs it on a file before it compares the file
//! with what it has. plumb runs no code of the project, and the command could
//! say that nothing has changed. So every filter is switched off, and git
//! compares the files as they are on disk.
//!
//! The index can already be wrong: after `git status` has asked a filter, it
//! says that the file has not changed. So git has to look into these files.
//!
//! Then a file of Git LFS always looks changed: in git there is only a small
//! text, the pointer, with the SHA-256 and the size of the file. plumb compares
//! with these itself. What another filter would have done is not known. The
//! file counts as changed, and the message names the filter.

use crate::git::{IndexCopy, IndexEntry, Repo, NO_GIT};
use crate::objects::{Batch, Entry, Objects};
use anyhow::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// The names of all filters that git could run.
#[derive(Debug, Default)]
pub struct Filters(BTreeSet<String>);

impl Filters {
    /// The filters in the configuration that counts for a repository.
    pub fn of(repo: &Repo) -> Result<Self> {
        let args = ["config", "-z", "--name-only", "--get-regexp", r"^filter\."];
        let out = repo.git(&args).output().context(NO_GIT)?;
        // 1 only means that there is no such setting.
        ensure!(
            out.status.success() || out.status.code() == Some(1),
            "cannot read the filters in the configuration of git: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
        let keys = String::from_utf8_lossy(&out.stdout);
        let names = keys.split('\0').filter_map(|key| {
            let (name, _) = key.strip_prefix("filter.")?.rsplit_once('.')?;
            Some(name.to_string())
        });
        Ok(Filters(names.collect()))
    }

    /// Gives the repositories in `entries`, and adds their filters. For a
    /// submodule git starts another git in it, and that one has settings of
    /// its own.
    pub fn add_nested(&mut self, outer: &Repo, entries: &[IndexEntry]) -> Result<Vec<Nested>> {
        let mut all = Vec::new();
        for entry in entries.iter().filter(|entry| entry.is_repository()) {
            let Some(repo) = Repo::nested(entry.on_disk(&outer.root))? else {
                continue;
            };
            self.0.extend(Self::of(&repo)?.0);
            let entries = repo.entries()?;
            all.push(Nested {
                path: entry.path.clone(),
                inner: self.add_nested(&repo, &entries)?,
                entries,
                repo,
            });
        }
        Ok(all)
    }

    /// Options that switch all of them off, to be put before a git command.
    pub fn off(&self) -> Result<Vec<String>> {
        let mut options = Vec::new();
        for name in &self.0 {
            // git takes the text up to the first `=` for the name of the
            // setting, and a damaged name is the name of another filter.
            if name.contains(['=', char::REPLACEMENT_CHARACTER]) {
                bail!(
                    "cannot switch off the git filter `{}` because of its name, and plumb does not run filters. Rename it in the configuration of git",
                    name.escape_debug()
                );
            }
            for setting in ["clean=", "smudge=", "process=", "required=false"] {
                options.extend(["-c".to_string(), format!("filter.{name}.{setting}")]);
            }
        }
        Ok(options)
    }

    /// The files that have one of these filters.
    pub fn files(&self, repo: &Repo, entries: &[IndexEntry]) -> Result<Filtered> {
        let mut filtered = Filtered::default();
        let files: Vec<&IndexEntry> = entries.iter().filter(|entry| entry.is_file()).collect();
        if self.0.is_empty() || files.is_empty() {
            return Ok(filtered);
        }
        let mut objects = None;
        for (entry, name) in files.iter().zip(repo.attribute("filter", &files)?) {
            if !self.0.contains(&name) {
                continue;
            }
            let path = entry.on_disk(&repo.root);
            // A file that is not there has changed without any filter, or it
            // was left out by a sparse checkout.
            let Ok(metadata) = path.symlink_metadata() else {
                continue;
            };
            filtered.ids.insert(entry.path.clone(), entry.id.clone());
            let objects = match &mut objects {
                Some(objects) => objects,
                none => none.insert(Batch::start(repo.git(&["cat-file", "--batch"]))?),
            };
            let pointer = Pointer::parse(&objects.read(&entry.id)?);
            // What git has written down about an unchanged file it has written
            // down after it asked the filter. Only a file of Git LFS with the
            // right size is not looked at again: these files are large.
            if pointer.as_ref().map(|p| p.size) != Some(metadata.len()) {
                filtered.unsure.push((*entry).clone());
            }
            match pointer {
                Some(pointer) => filtered
                    .pointers
                    .insert(entry.path.clone(), (pointer, path)),
                None => {
                    filtered.unknown.insert(entry.path.clone(), name);
                    None
                }
            };
        }
        Ok(filtered)
    }

    /// Whether something in a nested repository is not as in the commit that it
    /// is at. `is_dirty` means that git says so. But without the filters git
    /// says so for every file of Git LFS as well, and with them it may have
    /// missed a change before.
    pub fn nested_is_changed(
        &self,
        nested: &Nested,
        is_dirty: bool,
        off: &[String],
    ) -> Result<bool> {
        let filtered = self.files(&nested.repo, &nested.entries)?;
        let mut dirty = BTreeSet::new();
        if is_dirty || !filtered.unsure.is_empty() {
            let index = IndexCopy::new(&nested.repo, &[], &filtered.unsure, off)?;
            let status = index.run(&[
                "status",
                "--porcelain=2",
                "-z",
                "--untracked-files=normal",
                "--ignore-submodules=none",
            ])?;
            for entry in status.split('\0').filter(|entry| !entry.is_empty()) {
                // 1 XY SUBMODULE MODE_HEAD MODE_INDEX MODE_DISK ID_HEAD ID_INDEX PATH
                let fields: Vec<&str> = entry.splitn(9, ' ').collect();
                let ["1", ".M", kind, _, mode, mode_on_disk, _, _, path] = fields[..] else {
                    return Ok(true);
                };
                if mode != mode_on_disk {
                    return Ok(true);
                }
                // The second letter is `C` if it is at another commit.
                if kind.starts_with("S.") {
                    dirty.insert(path.to_string());
                } else if !filtered.is_same(path)? {
                    return Ok(true);
                }
            }
        }
        for inner in &nested.inner {
            if self.nested_is_changed(inner, dirty.remove(&inner.path), off)? {
                return Ok(true);
            }
        }
        Ok(!dirty.is_empty())
    }
}

/// A repository in a folder of another one.
pub struct Nested {
    /// From the root of the outer one.
    pub path: String,
    repo: Repo,
    entries: Vec<IndexEntry>,
    inner: Vec<Nested>,
}

/// Files of the index that have a filter.
#[derive(Debug, Default)]
pub struct Filtered {
    /// What git has for each of them that is on disk.
    ids: BTreeMap<String, String>,
    /// The files of Git LFS, and where they are.
    pointers: BTreeMap<String, (Pointer, PathBuf)>,
    /// The other files, with the name of the filter.
    pub unknown: BTreeMap<String, String>,
    /// Files for which the index can be wrong.
    pub unsure: Vec<IndexEntry>,
}

impl Filtered {
    /// Whether the file on disk is the one of Git LFS that the index names.
    fn is_same(&self, path: &str) -> Result<bool> {
        // Several names can look like this one.
        if path.contains(char::REPLACEMENT_CHARACTER) {
            return Ok(false);
        }
        match self.pointers.get(path) {
            Some((pointer, file)) => pointer.fits(file),
            None => Ok(false),
        }
    }

    /// Like [`Self::is_same`], for what the base commit has.
    pub fn is_same_as_base(&self, path: &str, objects: &Objects) -> Result<bool> {
        Ok(self.is_at_base(path, objects) && self.is_same(path)?)
    }

    fn is_at_base(&self, path: &str, objects: &Objects) -> bool {
        match (self.ids.get(path), objects.base().get(path)) {
            (Some(id), Some(Entry::File(base))) => id == base,
            _ => false,
        }
    }

    /// Files that are not in the index as they are in the base commit.
    pub fn changed_in_git<'b>(&'b self, objects: &'b Objects) -> impl Iterator<Item = &'b str> {
        let paths = self.ids.keys().map(String::as_str);
        paths.filter(|path| !self.is_at_base(path, objects))
    }
}

/// What git has in place of a file of Git LFS.
#[derive(Debug, PartialEq, Eq)]
struct Pointer {
    sha256: String,
    size: u64,
}

impl Pointer {
    /// Only the plain form: with an extension of Git LFS the SHA-256 belongs to
    /// what that extension has made of the file.
    fn parse(bytes: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(bytes).ok()?;
        let mut lines = text.lines();
        let version = lines.next()?.strip_prefix("version ")?;
        let is_known = [
            "https://git-lfs.github.com/spec/v1",
            "https://hawser.github.com/spec/v1",
        ]
        .contains(&version);
        let sha256 = lines.next()?.strip_prefix("oid sha256:")?;
        let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
        let is_hash = sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit());
        (is_known && is_hash && lines.next().is_none()).then(|| Pointer {
            sha256: sha256.to_ascii_lowercase(),
            size,
        })
    }

    /// Whether this is the file that the pointer stands for.
    fn fits(&self, path: &Path) -> Result<bool> {
        let failed = || format!("cannot read {path:?}");
        let mut file = match File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(failed),
        };
        // These files are large, so the cheap question comes first.
        if file.metadata().with_context(failed)?.len() != self.size {
            return Ok(false);
        }
        let mut hash = Sha256::new();
        std::io::copy(&mut file, &mut hash).with_context(failed)?;
        let hash: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
        Ok(hash == self.sha256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "4d7a214614ab2935c943f9e0ff69d22eadbb8f32b1258daaa5e2ca24d17e2393";

    #[test]
    fn reads_a_pointer() {
        let text = |version: &str, oid: &str, rest: &str| {
            format!("version {version}\noid sha256:{oid}\n{rest}").into_bytes()
        };
        let v1 = "https://git-lfs.github.com/spec/v1";
        let pointer = Pointer::parse(&text(v1, HASH, "size 12345\n"));
        let want = Pointer {
            sha256: HASH.to_string(),
            size: 12345,
        };
        assert_eq!(pointer, Some(want));
        for bytes in [
            text("https://example.com/spec/v1", HASH, "size 1\n"),
            text(v1, &HASH[1..], "size 1\n"),
            text(v1, &HASH.replace('4', "x"), "size 1\n"),
            text(v1, HASH, "size -1\n"),
            text(v1, HASH, "size 1\nmore\n"),
            text(v1, HASH, ""),
            b"\xFF".to_vec(),
            Vec::new(),
        ] {
            assert_eq!(
                Pointer::parse(&bytes),
                None,
                "{}",
                String::from_utf8_lossy(&bytes)
            );
        }
    }

    #[test]
    fn switches_filters_off_by_name() {
        let filters = |names: &[&str]| Filters(names.iter().map(|n| n.to_string()).collect());
        assert!(filters(&[]).off().unwrap().is_empty());
        let options = filters(&["a.b c"]).off().unwrap();
        assert_eq!(options[..2], ["-c", "filter.a.b c.clean="]);
        assert_eq!(options.len(), 8);
        for name in ["a=b", "a\u{fffd}"] {
            let error = filters(&["lfs", name]).off().unwrap_err().to_string();
            assert!(error.contains("because of its name"), "{error}");
        }
    }
}
