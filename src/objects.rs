//! Reads file versions from git through one long-running process.
//!
//! A process per file takes longer than everything else plumb does together:
//! with a thousand projects that was half a minute or more. One
//! `git cat-file --batch` answers any number of requests.
//!
//! It is asked for object ids, never for paths. A request is one line, so a
//! path with a line break would be two, and the answer "missing" does not
//! tell an absent file from a damaged repository. The paths therefore come
//! from a listing: what is not listed does not exist, and what is listed must
//! be readable, or the run ends with an error.

use crate::git::{git, run_git, NO_GIT};
use anyhow::{bail, ensure, Context, Result};
use std::cell::{OnceCell, RefCell};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};

/// What git has for a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    /// A file, by its object id.
    File(String),
    /// Several versions, because a merge is not finished (index only).
    Conflict,
}

/// Every file by its path from the repository root. Submodules are left out.
pub type Listing = BTreeMap<String, Entry>;

/// Everything here is loaded or started when it is first needed.
#[derive(Debug, Default)]
pub struct Objects {
    base: OnceCell<Listing>,
    index: OnceCell<Listing>,
    batch: RefCell<Option<Batch>>,
}

impl Objects {
    /// The files of commit `rev`. Always call it with the same one.
    pub fn base(&self, root: &Path, rev: &str) -> Result<&Listing> {
        load_once(&self.base, || {
            let out = run_git(Some(root), &["ls-tree", "-r", "-z", rev])?;
            Ok(parse_tree_z(&out))
        })
    }

    /// The files in the index.
    pub fn index(&self, root: &Path) -> Result<&Listing> {
        load_once(&self.index, || {
            let out = run_git(Some(root), &["ls-files", "-s", "-z"])?;
            Ok(parse_index_z(&out))
        })
    }

    /// The content of a listed file.
    pub fn read(&self, root: &Path, id: &str) -> Result<Vec<u8>> {
        let mut slot = self.batch.borrow_mut();
        if slot.is_none() {
            *slot = Some(Batch::start(root)?);
        }
        let content = slot.as_mut().expect("started above").read(id);
        if content.is_err() {
            // The next answer could belong to this request.
            *slot = None;
        }
        content
    }
}

fn load_once(cell: &OnceCell<Listing>, load: impl FnOnce() -> Result<Listing>) -> Result<&Listing> {
    if let Some(listing) = cell.get() {
        return Ok(listing);
    }
    let listing = load()?;
    Ok(cell.get_or_init(|| listing))
}

/// Parses `git ls-tree -r -z`: `MODE SPACE TYPE SPACE ID TAB PATH NUL ...`.
fn parse_tree_z(output: &str) -> Listing {
    parse_entries_z(output, |fields| match fields {
        [_, "blob", id] => Some(Entry::File(id.to_string())),
        _ => None,
    })
}

/// Parses `git ls-files -s -z`: `MODE SPACE ID SPACE STAGE TAB PATH NUL ...`.
/// Stage 0 is a normal entry; the others are the sides of a conflict.
fn parse_index_z(output: &str) -> Listing {
    parse_entries_z(output, |fields| match fields {
        ["160000", ..] => None,
        [_, id, "0"] => Some(Entry::File(id.to_string())),
        _ => Some(Entry::Conflict),
    })
}

fn parse_entries_z(output: &str, entry: impl Fn(&[&str]) -> Option<Entry>) -> Listing {
    output
        .split('\0')
        .filter_map(|line| {
            // Only the first tab is a separator: a path may contain more.
            let (info, path) = line.split_once('\t')?;
            let fields: Vec<&str> = info.split(' ').collect();
            Some((path.to_string(), entry(&fields)?))
        })
        .collect()
}

/// A running `git cat-file --batch`.
///
/// Each request is answered in full before the next one is sent. The request
/// is one short line, so neither side can end up waiting for the other. Error
/// output is not captured, because a full third pipe could block git.
#[derive(Debug)]
struct Batch {
    process: Child,
    /// `None` only while the process is being ended.
    pipes: Option<(ChildStdin, BufReader<ChildStdout>)>,
}

impl Batch {
    fn start(root: &Path) -> Result<Self> {
        let mut process = git(Some(root), &["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .context(NO_GIT)?;
        let pipes = process.stdin.take().zip(process.stdout.take());
        Ok(Batch {
            process,
            pipes: pipes.map(|(input, output)| (input, BufReader::new(output))),
        })
    }

    /// The answer is `ID SPACE TYPE SPACE SIZE LF CONTENT LF`, or
    /// `ID SPACE missing LF`.
    fn read(&mut self, id: &str) -> Result<Vec<u8>> {
        let failed = || format!("`git cat-file --batch` failed to read object {id}");
        let (input, output) = self.pipes.as_mut().with_context(failed)?;
        input
            .write_all(format!("{id}\n").as_bytes())
            .with_context(failed)?;

        let mut header = Vec::new();
        output.read_until(b'\n', &mut header).with_context(failed)?;
        let header = String::from_utf8_lossy(&header);
        let fields: Vec<&str> = header.split_whitespace().collect();
        let size: u64 = match fields[..] {
            [_, "blob", size] => size.parse().with_context(failed)?,
            [_, "missing"] => bail!("object {id} is missing: the repository is incomplete"),
            // Nothing at all means that git has stopped.
            _ => bail!("{}: got {header:?}", failed()),
        };
        let mut content = Vec::new();
        output
            .take(size + 1)
            .read_to_end(&mut content)
            .with_context(failed)?;
        // The size and the line feed behind the content show a cut-off answer.
        ensure!(
            content.len() as u64 == size + 1 && content.pop() == Some(b'\n'),
            "{}: the answer is incomplete",
            failed()
        );
        Ok(content)
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        // With both pipes closed git has nothing to wait for and ends.
        self.pipes = None;
        let _ = self.process.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(id: &str) -> Entry {
        Entry::File(id.to_string())
    }

    /// Every entry ends with NUL, as with `-z`.
    fn lines(entries: &[&str]) -> String {
        entries.iter().map(|e| format!("{e}\0")).collect()
    }

    #[test]
    fn parses_a_tree() {
        let got = parse_tree_z(&lines(&[
            "100644 blob aa\ta.cs",
            "120000 blob bb\tdir/link",
            "160000 commit cc\tsub",
            "100644 blob dd\tnew\nline\tand tab.cs",
        ]));
        let want = [
            ("a.cs", file("aa")),
            ("dir/link", file("bb")),
            ("new\nline\tand tab.cs", file("dd")),
        ];
        assert_eq!(got, want.map(|(p, e)| (p.to_string(), e)).into());
        assert!(parse_tree_z("").is_empty());
    }

    #[test]
    fn parses_the_index() {
        let got = parse_index_z(&lines(&[
            "100644 aa 0\ta.cs",
            "100644 b1 1\tb.cs",
            "100644 b2 2\tb.cs",
            "160000 cc 0\tsub",
        ]));
        let want = [("a.cs", file("aa")), ("b.cs", Entry::Conflict)];
        assert_eq!(got, want.map(|(p, e)| (p.to_string(), e)).into());
    }
}
