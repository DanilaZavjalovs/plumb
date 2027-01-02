//! Rule `migration-edited`: database migrations that exist at the base commit
//! and are changed or deleted instead of being followed by a new one.
//!
//! A migration tool keeps a record in each database of what has run there,
//! and does not run it again. An edit then reaches new databases only.
//! plumb cannot know where a migration has run; it only says that the
//! migration is already in the base branch.
//!
//! A migration is recognized by what the tool itself goes by, never by a
//! folder name alone:
//!
//! | tool    | recognized by                                     | goes by   |
//! |---------|---------------------------------------------------|-----------|
//! | EF Core | `<14 digits>_*.cs` with `[Migration("...")]` in it | attribute |
//! |         | or in the `.Designer.cs` next to it               |           |
//! | Flyway  | `V<version>__*.sql` below `db/migration/`         | file name |
//! | Prisma  | `*/migration.sql` with `migration_lock.toml` in   | folder    |
//! |         | the folder above                                  | name      |
//! | other   | `[migrations] paths` in the policy                | path      |

use super::weakened_test::csharp;
use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::{decode, ChangeSet, Status};
use crate::policy::{glob, Migrations};
use anyhow::Result;
use globset::GlobMatcher;
use std::collections::{BTreeMap, BTreeSet, HashMap};

const RULE: &str = "migration-edited";

/// The end of the name of the file that EF Core generates for a migration.
const DESIGNER: &str = ".Designer.cs";

/// Prisma writes this file into the folder with the migrations.
const PRISMA_LOCK: &str = "migration_lock.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Tool {
    EfCore,
    Flyway,
    Prisma,
    /// Named by the policy.
    Other,
}

impl Tool {
    /// What an edit means for a database that already has the migration.
    fn effect(self) -> &'static str {
        match self {
            Tool::EfCore => {
                "EF Core goes by the ID, so a database that already has it will not get this change"
            }
            Tool::Flyway => {
                "Flyway keeps a checksum, so by default `migrate` stops with an error on a database that already has it"
            }
            Tool::Prisma => {
                "Prisma does not run it again on a database that already has it; `migrate deploy` only warns"
            }
            Tool::Other => {
                "most tools do not run a migration again, so a database that already has it may not get this change"
            }
        }
    }

    /// Tool and what it goes by, for a migration at another path.
    fn goes_by(self) -> &'static str {
        match self {
            Tool::EfCore => "EF Core goes by the ID",
            Tool::Flyway => "Flyway goes by the file name",
            Tool::Prisma => "Prisma goes by the folder name",
            Tool::Other => "many tools go by the name or path",
        }
    }
}

/// One migration at the base commit, or a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Migration {
    tool: Tool,
    /// What the tool goes by, as written.
    id: String,
    /// The folder with the migrations, with a `/` at the end.
    folder: String,
    main: String,
    /// The generated file next to `main` (EF Core).
    designer: Option<String>,
}

/// Gives the text of a file at one side of the comparison.
type Read<'a> = &'a dyn Fn(&str) -> Result<Option<String>>;

/// The `[migrations]` section of the policy.
struct Settings {
    paths: Vec<GlobMatcher>,
    exclude: Vec<GlobMatcher>,
}

impl Settings {
    fn excludes(&self, path: &str) -> bool {
        self.exclude.iter().any(|glob| glob.is_match(path))
    }

    fn identify(&self, path: &str, read: Read) -> Result<Option<Migration>> {
        if let Some(migration) = ef_core(path, read)? {
            return Ok(Some(migration));
        }
        if let Some(migration) = flyway(path) {
            return Ok(Some(migration));
        }
        if let Some(migration) = prisma(path, read)? {
            return Ok(Some(migration));
        }
        Ok(self.other(path))
    }

    fn other(&self, path: &str) -> Option<Migration> {
        let (folder, name) = split(path);
        // These lie next to migrations and are meant to change.
        let helper = name.ends_with("ModelSnapshot.cs")
            || name.starts_with("R__") && name.ends_with(".sql")
            || name == PRISMA_LOCK;
        let named = !helper && self.paths.iter().any(|glob| glob.is_match(path));
        named.then(|| Migration {
            tool: Tool::Other,
            id: path.to_string(),
            folder: folder.to_string(),
            main: path.to_string(),
            designer: None,
        })
    }
}

/// Repeatable migrations (`R__*.sql`) are meant to be edited: Flyway runs
/// them again when they change.
fn flyway(path: &str) -> Option<Migration> {
    const HOME: &str = "db/migration/";
    let (folder, name) = split(path);
    if !folder.starts_with(HOME) && !folder.contains(&format!("/{HOME}")) {
        return None;
    }
    let (version, _) = name
        .strip_prefix('V')?
        .strip_suffix(".sql")?
        .split_once("__")?;
    let is_version = version.starts_with(|c: char| c.is_ascii_digit())
        && version
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '_');
    is_version.then(|| Migration {
        tool: Tool::Flyway,
        id: name.to_string(),
        folder: folder.to_string(),
        main: path.to_string(),
        designer: None,
    })
}

fn prisma(path: &str, read: Read) -> Result<Option<Migration>> {
    let Some(own_folder) = path.strip_suffix("/migration.sql") else {
        return Ok(None);
    };
    let (folder, name) = split(own_folder);
    if read(&format!("{folder}{PRISMA_LOCK}"))?.is_none() {
        return Ok(None);
    }
    Ok(Some(Migration {
        tool: Tool::Prisma,
        id: name.to_string(),
        folder: folder.to_string(),
        main: path.to_string(),
        designer: None,
    }))
}

/// Splits a path into the folder, with a `/` at the end, and the file name.
fn split(path: &str) -> (&str, &str) {
    path.split_at(path.rfind('/').map_or(0, |slash| slash + 1))
}

fn ef_core(path: &str, read: Read) -> Result<Option<Migration>> {
    let (folder, name) = split(path);
    let stem = name
        .strip_suffix(DESIGNER)
        .or_else(|| name.strip_suffix(".cs"));
    let Some(stem) = stem.filter(|s| has_timestamp(s)) else {
        return Ok(None);
    };
    let main = format!("{folder}{stem}.cs");
    let designer = format!("{folder}{stem}{DESIGNER}");
    let (main_text, designer_text) = (read(&main)?, read(&designer)?);
    let texts = [&designer_text, &main_text];
    let Some(id) = texts.into_iter().flatten().find_map(|text| ef_id(text)) else {
        return Ok(None);
    };
    let designer = designer_text.map(|_| designer);
    let (main, designer) = match (main_text, designer) {
        (None, Some(designer)) => (designer, None),
        (_, designer) => (main, designer),
    };
    Ok(Some(Migration {
        tool: Tool::EfCore,
        id,
        folder: folder.to_string(),
        main,
        designer,
    }))
}

/// `20240131120000_Name`, the form of every name that EF Core generates.
fn has_timestamp(stem: &str) -> bool {
    let bytes = stem.as_bytes();
    bytes.len() > 15 && bytes[..14].iter().all(u8::is_ascii_digit) && bytes[14] == b'_'
}

/// The ID in a line like `[Migration("20240131120000_Name")]`, also together
/// with other attributes. A number without quotes is FluentMigrator.
fn ef_id(text: &str) -> Option<String> {
    const NAME: &str = "Migration";
    let attributes = text.lines().map(str::trim_start);
    attributes.filter(|l| l.starts_with('[')).find_map(|line| {
        line.match_indices(NAME).find_map(|(at, _)| {
            let is_word = |c: char| c.is_alphanumeric() || c == '_';
            if line[..at].ends_with(is_word) {
                return None;
            }
            let rest = &line[at + NAME.len()..];
            let rest = rest.strip_prefix("Attribute").unwrap_or(rest);
            let rest = rest.trim_start().strip_prefix('(')?;
            let rest = rest.trim_start().strip_prefix('"')?;
            // It is printed, and an escape sequence could hide other findings.
            Some(rest.split_once('"')?.0.escape_debug().to_string())
        })
    })
}

/// What happened to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Same,
    Whitespace,
    /// Only in `using` directives and comments, and perhaps whitespace.
    UsingsComments,
    Edited,
    Gone,
}

/// Whether two versions differ only in whitespace, line endings or encoding.
fn only_whitespace(old: &[u8], new: &[u8]) -> bool {
    let (old_text, new_text) = (decode(old), decode(new));
    let lossy = |text: &str| text.contains(char::REPLACEMENT_CHARACTER);
    if lossy(&old_text) || lossy(&new_text) {
        // An old code page: different letters can look the same as text.
        let solid = |bytes: &[u8]| -> Vec<u8> {
            let all = bytes.iter().copied();
            all.filter(|b| !b.is_ascii_whitespace()).collect()
        };
        return solid(old) == solid(new);
    }
    let solid = |text: &str| -> String {
        let text = text.trim_start_matches('\u{feff}');
        text.chars().filter(|c| !c.is_whitespace()).collect()
    };
    solid(&old_text) == solid(&new_text)
}

/// Whether two versions of a C# file differ only in `using` directives,
/// comments and whitespace.
fn only_usings_or_comments(old: &[u8], new: &[u8]) -> Result<bool> {
    let code = |bytes| csharp::code_only(&decode(bytes));
    let (Some(old), Some(new)) = (code(old)?, code(new)?) else {
        return Ok(false);
    };
    // Different letters of an old code page can look the same as text.
    let is_clear = !old.contains(char::REPLACEMENT_CHARACTER);
    Ok(is_clear && only_whitespace(old.as_bytes(), new.as_bytes()))
}

/// The content with `\n` as the line ending.
fn unix(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for (i, byte) in bytes.iter().enumerate() {
        if *byte != b'\r' || bytes.get(i + 1) != Some(&b'\n') {
            out.push(*byte);
        }
    }
    out
}

/// Paths of files by their extension and content.
type Contents = HashMap<(String, Vec<u8>), Vec<String>>;

/// The changed files by what happened to their paths, and what is needed to
/// find a deleted migration at another place.
struct Changed<'a> {
    changes: &'a ChangeSet,
    /// Changed or deleted at a path that exists at the base.
    touched: BTreeSet<&'a str>,
    deleted: BTreeSet<&'a str>,
    /// A file can be in both sets: `git rm --cached` leaves it on disk.
    added: BTreeSet<&'a str>,
    /// Migrations among the added files, in the order of their paths.
    arrived: Vec<Migration>,
    /// The added files; each is used once.
    contents: Option<Contents>,
}

impl<'a> Changed<'a> {
    fn new(changes: &'a ChangeSet) -> Self {
        let paths = |wanted: fn(Status) -> bool| {
            let files = changes.files.iter().filter(|f| !f.repository);
            let files = files.filter(|f| wanted(f.status));
            files.map(|f| f.path.as_str()).collect::<BTreeSet<_>>()
        };
        Changed {
            changes,
            touched: paths(|s| s != Status::Added),
            deleted: paths(|s| s == Status::Deleted),
            added: paths(|s| s == Status::Added),
            arrived: Vec::new(),
            contents: None,
        }
    }

    fn is_gone(&self, path: &str) -> bool {
        self.deleted.contains(path) && !self.added.contains(path)
    }

    fn bytes_new(&self, path: &str) -> Result<Option<Vec<u8>>> {
        // A file that is deleted on disk can still be in the index.
        if self.is_gone(path) {
            return Ok(None);
        }
        self.changes.bytes_new(path)
    }

    fn read_new(&self, path: &str) -> Result<Option<String>> {
        Ok(self.bytes_new(path)?.map(|bytes| decode(&bytes)))
    }

    /// Looks for migrations among the added files.
    fn find_arrived(&mut self, settings: &Settings) -> Result<()> {
        let mut found: Vec<Migration> = Vec::new();
        for path in self.added.iter().filter(|p| !self.deleted.contains(*p)) {
            if let Some(migration) = settings.identify(path, &|p| self.read_new(p))? {
                if !found.contains(&migration) {
                    found.push(migration);
                }
            }
        }
        self.arrived = found;
        Ok(())
    }

    /// An added file with the content of `old`, a file that is gone.
    fn same_content(&mut self, old: &str) -> Result<Option<String>> {
        let extension = |path: &str| split(path).1.rsplit('.').next().map(str::to_lowercase);
        let wanted = extension(old).unwrap_or_default();
        if self.contents.is_none() {
            let mut all = Contents::new();
            // The last one is taken first, so this is the order of the paths.
            for path in self.added.iter().rev() {
                let kind = extension(path).unwrap_or_default();
                if let Some(bytes) = self.bytes_new(path)? {
                    let same = all.entry((kind, unix(&bytes))).or_default();
                    same.push(path.to_string());
                }
            }
            self.contents = Some(all);
        }
        let Some(bytes) = self.changes.bytes_old(old)? else {
            return Ok(None);
        };
        let all = self.contents.as_mut().expect("set above");
        let Some(same) = all.get_mut(&(wanted, unix(&bytes))) else {
            return Ok(None);
        };
        // Of several, the one whose path ends most like the old one.
        let alike = |path: &str| {
            let pairs = path.bytes().rev().zip(old.bytes().rev());
            pairs.take_while(|(a, b)| a == b).count()
        };
        let best = (0..same.len()).max_by_key(|i| alike(&same[*i]));
        Ok(best.map(|i| same.remove(i)))
    }

    /// Where the file `old` of a migration is now. `home` is its place in a
    /// migration with the same ID that has arrived.
    fn locate(&mut self, old: &str, home: Option<&String>) -> Result<Option<String>> {
        if !self.is_gone(old) {
            return Ok(Some(old.to_string()));
        }
        match home {
            Some(path) => Ok(Some(path.clone())),
            None => self.same_content(old),
        }
    }

    /// Like [`Self::compare`], and looks for what is not code in C#.
    fn compare_csharp(&self, old: &str, new: Option<&String>) -> Result<State> {
        let state = self.compare(old, new)?;
        if let (State::Edited, Some(new)) = (state, new) {
            let versions = (self.changes.bytes_old(old)?, self.bytes_new(new)?);
            if let (Some(old), Some(new)) = versions {
                if only_usings_or_comments(&old, &new)? {
                    return Ok(State::UsingsComments);
                }
            }
        }
        Ok(state)
    }

    fn compare(&self, old: &str, new: Option<&String>) -> Result<State> {
        let Some(new) = new else {
            return Ok(State::Gone);
        };
        if old == new && !self.touched.contains(old) {
            return Ok(State::Same);
        }
        let versions = (self.changes.bytes_old(old)?, self.bytes_new(new)?);
        let (Some(before), Some(after)) = versions else {
            return Ok(State::Gone);
        };
        // For a file that git compares it takes care of `core.autocrlf`; an
        // added one can have other line endings on disk just because of that.
        let same =
            before == after || self.added.contains(new.as_str()) && unix(&before) == unix(&after);
        Ok(match same {
            true => State::Same,
            false if only_whitespace(&before, &after) => State::Whitespace,
            false => State::Edited,
        })
    }
}

/// What to say about one migration.
enum Verdict {
    Silent,
    /// Collected, because several of them are one finding.
    Deleted,
    Finding(Finding),
}

fn finding(
    code: &'static str,
    severity: Severity,
    file: &str,
    subject: Option<String>,
    message: String,
) -> Finding {
    Finding::new(
        RULE,
        code,
        severity,
        file.to_string(),
        None,
        subject,
        message,
    )
}

pub struct MigrationEdited(Settings);

/// Said about every migration that is still there.
fn known(id: &str, moved: Option<&String>) -> String {
    let place = moved.map(|p| format!(" (now `{p}`)")).unwrap_or_default();
    format!("migration `{id}`{place} is already in the base branch")
}

fn edited(migration: &Migration, moved: Option<&String>) -> Finding {
    finding(
        "migration-edited",
        Severity::Error,
        &migration.main,
        None,
        format!(
            "{}, but was edited: {}. Create a new migration instead",
            known(&migration.id, moved),
            migration.tool.effect()
        ),
    )
}

fn whitespace(migration: &Migration, file: &str, moved: Option<&String>) -> Finding {
    // `ChecksumCalculator` in Flyway adds up the lines as they are.
    let note = match migration.tool {
        Tool::Flyway => ". Spaces count for the checksum of Flyway, line endings do not",
        _ => "",
    };
    finding(
        "migration-edited.whitespace",
        Severity::Warning,
        file,
        None,
        format!(
            "{}; only whitespace, line endings or the encoding were changed{note}",
            known(&migration.id, moved)
        ),
    )
}

fn usings_comments(migration: &Migration, moved: Option<&String>) -> Finding {
    finding(
        "migration-edited.usings-comments",
        Severity::Warning,
        &migration.main,
        None,
        format!(
            "{}; only `using` directives or comments were changed",
            known(&migration.id, moved)
        ),
    )
}

fn renamed(migration: &Migration, new: &str, severity: Severity, effect: &str) -> Finding {
    finding(
        "migration-edited.renamed",
        severity,
        &migration.main,
        Some(new.to_string()),
        format!(
            "{}, but was moved to `{new}`: {}, {effect}",
            known(&migration.id, None),
            migration.tool.goes_by()
        ),
    )
}

impl MigrationEdited {
    pub fn new(cfg: &Migrations) -> Result<Self> {
        let globs = |all: &[String]| all.iter().map(|p| glob(p)).collect::<Result<_>>();
        Ok(Self(Settings {
            paths: globs(&cfg.paths)?,
            exclude: globs(&cfg.exclude)?,
        }))
    }

    fn judge(&self, migration: &Migration, changed: &mut Changed) -> Result<Verdict> {
        match migration.tool {
            Tool::EfCore => self.judge_ef_core(migration, changed),
            Tool::Flyway | Tool::Prisma | Tool::Other => self.judge_file(migration, changed),
        }
    }

    /// For tools with one file per migration that go by its name.
    fn judge_file(&self, migration: &Migration, changed: &mut Changed) -> Result<Verdict> {
        let main = &migration.main;
        // The same name elsewhere can belong to another service, so a file
        // that is gone is only looked for by its content.
        let new = changed.locate(main, None)?;
        let moved = new.as_ref().filter(|new| *new != main);
        let result = match (changed.compare(main, new.as_ref())?, moved) {
            (State::Gone, _) => return Ok(Verdict::Deleted),
            (State::Edited | State::UsingsComments, _) => edited(migration, moved),
            (State::Whitespace, _) => whitespace(migration, main, moved),
            (State::Same, None) => return Ok(Verdict::Silent),
            (State::Same, Some(new)) => {
                let there = self.0.identify(new, &|p| changed.read_new(p))?;
                let there = there.filter(|m| m.tool == migration.tool);
                let id = &migration.id;
                let (severity, effect) = match there {
                    Some(m) if m.id == *id => (Severity::Info, "and that is the same".to_string()),
                    _ if migration.tool == Tool::Other => (
                        Severity::Error,
                        "so this can count as another migration. Restore the path".to_string(),
                    ),
                    Some(_) => (
                        Severity::Error,
                        format!("so it will not find `{id}` any more. Restore the name"),
                    ),
                    None => (
                        Severity::Error,
                        format!(
                            "and by default it will not find `{id}` any more. Restore the path"
                        ),
                    ),
                };
                renamed(migration, new, severity, &effect)
            }
        };
        Ok(Verdict::Finding(result))
    }

    fn judge_ef_core(&self, migration: &Migration, changed: &mut Changed) -> Result<Verdict> {
        let Migration { id, main, .. } = migration;
        let same_id = |m: &&Migration| m.tool == Tool::EfCore && m.id.eq_ignore_ascii_case(id);
        let home = changed.arrived.iter().find(same_id).cloned();
        let designer = migration.designer.as_ref();
        let designer = designer.filter(|path| !self.0.excludes(path));
        // Only one of the two files may have arrived; then it is the main one.
        let (home_designer, home_main): (Vec<String>, Vec<String>) = home
            .into_iter()
            .flat_map(|h| h.designer.into_iter().chain([h.main]))
            .partition(|path| path.ends_with(DESIGNER));

        let new_main = changed.locate(main, home_main.first())?;
        let main_state = changed.compare_csharp(main, new_main.as_ref())?;
        let (new_designer, designer_state) = match designer {
            None => (None, State::Same),
            Some(old) => {
                let new = changed.locate(old, home_designer.first())?;
                let state = changed.compare(old, new.as_ref())?;
                (new, state)
            }
        };
        if main_state == State::Gone {
            return Ok(Verdict::Deleted);
        }

        let moved = [(Some(main), &new_main), (designer, &new_designer)]
            .into_iter()
            .find_map(|(old, new)| new.as_ref().filter(|new| old.is_some_and(|o| o != *new)));
        let start = known(id, moved);

        let mut new_id = None;
        for path in [&new_designer, &new_main].into_iter().flatten() {
            if new_id.is_none() {
                new_id = changed.read_new(path)?.and_then(|text| ef_id(&text));
            }
        }
        if let (None, Some(path)) = (&new_id, &new_main) {
            // The generated file may be a new one, next to the renamed file.
            new_id = ef_core(path, &|p| changed.read_new(p))?.map(|m| m.id);
        }
        let same_id = new_id
            .as_ref()
            .is_some_and(|new| new.eq_ignore_ascii_case(id));
        // The ID can be in a file that the policy excludes.
        let excluded = designer.is_none() && migration.designer.is_some();
        if !same_id && !excluded {
            let (what, effect) = match &new_id {
                Some(new) => (
                    format!("its ID was changed to `{new}`"),
                    "EF Core goes by the ID, so it will run this migration again where it has already run",
                ),
                None => (
                    "it has lost its ID, the attribute `[Migration(\"...\")]`".to_string(),
                    "EF Core will not find this migration any more",
                ),
            };
            return Ok(Verdict::Finding(finding(
                "migration-edited.id",
                Severity::Error,
                main,
                new_id,
                format!("{start}, but {what}: {effect}. Restore the ID"),
            )));
        }

        let result = match (main_state, designer_state) {
            (State::Edited, _) => edited(migration, moved),
            (_, State::Edited | State::Gone) => {
                let what = match designer_state {
                    State::Gone => "deleted",
                    _ => "edited",
                };
                finding(
                    "migration-edited.designer",
                    Severity::Warning,
                    designer.unwrap_or(main),
                    None,
                    format!("{start}, but its generated file `*{DESIGNER}` was {what}: it is not meant to be changed by hand"),
                )
            }
            (State::UsingsComments, _) => usings_comments(migration, moved),
            (State::Whitespace, _) => whitespace(migration, main, moved),
            (_, State::Whitespace) => whitespace(migration, designer.unwrap_or(main), moved),
            _ => match moved {
                None => return Ok(Verdict::Silent),
                Some(new) => renamed(migration, new, Severity::Info, "and that is the same"),
            },
        };
        Ok(Verdict::Finding(result))
    }

    /// One finding for all migrations that are gone from one folder.
    fn deleted(folder: &str, gone: &[&Migration], new: usize) -> Finding {
        if let [only] = gone {
            return finding(
                "migration-edited.deleted",
                Severity::Error,
                &only.main,
                None,
                format!(
                    "migration `{}` is already in the base branch, but was deleted: a database that already has it stays as it is, and a new one will differ. Restore it and undo its effect in a new migration",
                    only.id
                ),
            );
        }
        let mut ids: Vec<&str> = gone.iter().map(|m| m.id.as_str()).collect();
        ids.sort_unstable();
        let added = match new {
            1 => "1 new migration was added".to_string(),
            n => format!("{n} new migrations were added"),
        };
        finding(
            "migration-edited.deleted-many",
            Severity::Error,
            if folder.is_empty() { "./" } else { folder },
            None,
            format!(
                "{} migrations that are already in the base branch were deleted here, from `{}` to `{}`, and {added}. If old migrations are being merged on purpose, a database that already has them must not run the new one again: plan that before merging",
                ids.len(),
                ids[0],
                ids[ids.len() - 1],
            ),
        )
    }
}

impl Rule for MigrationEdited {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut changed = Changed::new(changes);
        let mut at_base: BTreeMap<String, Migration> = BTreeMap::new();
        for path in changed.touched.iter().filter(|p| !self.0.excludes(p)) {
            if let Some(migration) = self.0.identify(path, &|p| changes.read_old(p))? {
                at_base.insert(migration.main.clone(), migration);
            }
        }
        if at_base.is_empty() {
            return Ok(Vec::new());
        }
        changed.find_arrived(&self.0)?;

        let mut out = Vec::new();
        let mut deleted: BTreeMap<&str, Vec<&Migration>> = BTreeMap::new();
        for migration in at_base.values() {
            match self.judge(migration, &mut changed)? {
                Verdict::Silent => {}
                Verdict::Finding(finding) => out.push(finding),
                Verdict::Deleted => deleted
                    .entry(&migration.folder)
                    .or_default()
                    .push(migration),
            }
        }
        for (folder, gone) in deleted {
            let is_new = |m: &&Migration| {
                let same = |old: &Migration| old.id.eq_ignore_ascii_case(&m.id);
                m.folder == folder && !at_base.values().any(same)
            };
            let new = changed.arrived.iter().filter(is_new).count();
            out.push(Self::deleted(folder, &gone, new));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_ef_id() {
        let id = |text: &str| ef_id(text);
        let want = Some("20240101120000_Init".to_string());
        for line in [
            "    [Migration(\"20240101120000_Init\")]",
            "[DbContext(typeof(C)), Migration( \"20240101120000_Init\" )]",
            "[MigrationAttribute(\"20240101120000_Init\")]",
            "[EF.Migration (\"20240101120000_Init\")] // text",
        ] {
            assert_eq!(
                id(&format!("using X;\r\n{line}\r\nclass Y")),
                want,
                "{line}"
            );
        }
        for line in [
            "// [Migration(\"20240101120000_Init\")]",
            "[Migration(20240101120000)]",
            "[MyMigration(\"x\")]",
            "[Migration(\"cut off",
            "[Migration]",
            "x = Migration(\"y\");",
            "",
        ] {
            assert_eq!(id(line), None, "{line}");
        }
    }

    #[test]
    fn an_id_cannot_control_the_terminal() {
        let id = |text: &str| ef_id(&format!("[Migration(\"{text}\")]")).unwrap();
        assert_eq!(id("1_A\u{1b}[2K\u{202e}"), "1_A\\u{1b}[2K\\u{202e}");
        assert_eq!(
            id("1_\u{426}\u{435}\u{43d}\u{44b}"),
            "1_\u{426}\u{435}\u{43d}\u{44b}"
        );
    }

    #[test]
    fn recognizes_generated_names() {
        assert!(has_timestamp("20240101120000_Init"));
        for name in [
            "20240101120000_",
            "2024010112000_Init",
            "x",
            "20240101120000Init",
        ] {
            assert!(!has_timestamp(name), "{name}");
        }
        // The 15th byte is inside a character.
        assert!(!has_timestamp("2024010112000\u{e9}\u{e9}\u{e9}"));
    }

    #[test]
    fn tells_whitespace_from_other_changes() {
        for (old, new) in [
            (&b"a b"[..], &b"a  b\r\n"[..]),
            (b"a", b"\xEF\xBB\xBFa"),
            (b"ab", b"\xFF\xFEa\0b\0"),
            // Windows-1251, not valid UTF-8.
            (b"\xE0 \xE1", b"\xE0\t\xE1"),
        ] {
            assert!(only_whitespace(old, new), "{old:?} {new:?}");
        }
        for (old, new) in [(&b"a b"[..], &b"a c"[..]), (b"\xE0", b"\xE1"), (b"", b"a")] {
            assert!(!only_whitespace(old, new), "{old:?} {new:?}");
        }
    }
}
