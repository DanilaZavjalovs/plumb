//! Risky files in which only versions were changed.
//!
//! Most changes of workflows and of `.config/dotnet-tools.json` come from a bot
//! that updates versions. An error for each of them teaches people to overlook
//! the errors, so these are warnings. That is only safe if nothing else has
//! changed, so the rest of the file has to be the same text, and whatever is
//! not plainly a version makes it a normal change of a risky file:
//!
//! | file | may change |
//! |------|------------|
//! | workflows and local actions | the reference behind `@` in `uses:`, and the version in the comment behind it |
//! | `dotnet-tools.json` | `version` of a tool |
//! | `Directory.Build.props`, `.targets` | versions of packages and of the project itself |
//!
//! A lower version is no update. A reference to a commit must not become a tag
//! or a branch, because these can be moved.

use super::nuget::{compare_versions, item_kind};
use std::cmp::Ordering;
use std::collections::BTreeMap;
use std::ops::Range;

/// What to say about a file in which only versions were changed. `pattern` is
/// the one that makes the file a risky one. Nothing if there is another change,
/// or if plumb cannot tell.
pub fn describe(pattern: &str, path: &str, old: &str, new: &str) -> Option<String> {
    let is_lossy = |text: &str| text.contains(char::REPLACEMENT_CHARACTER);
    if is_lossy(old) || is_lossy(new) {
        return None;
    }
    // git may write other line endings than it has.
    let (old, new) = (&old.replace("\r\n", "\n"), &new.replace("\r\n", "\n"));
    let path = path.to_ascii_lowercase();
    let is_yaml = path.ends_with(".yml") || path.ends_with(".yaml");
    let changed = match pattern {
        ".github/workflows/" | ".github/actions/" if is_yaml => actions(old, new),
        ".config/dotnet-tools.json" => tools(old, new),
        "directory.build.props" | "directory.build.targets" => msbuild(old, new),
        _ => None,
    }?;
    Some(changed.to_string()).filter(|text| !text.is_empty())
}

/// What was changed.
#[derive(Debug, Default)]
struct Changed {
    /// As `name from 1.0 to 2.0`, each once.
    versions: Vec<String>,
    /// There is a new commit.
    commit: bool,
    /// There is one for a version that had another commit before.
    same_version: bool,
}

impl Changed {
    fn add(&mut self, name: &str, old: &str, new: &str) {
        let text = format!("`{}` from {old} to {new}", name.escape_debug());
        if !self.versions.contains(&text) {
            self.versions.push(text);
        }
    }
}

impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const SHOWN: usize = 3;
        write!(
            f,
            "{}",
            self.versions[..self.versions.len().min(SHOWN)].join(", ")
        )?;
        if self.versions.len() > SHOWN {
            write!(f, " and {} more", self.versions.len() - SHOWN)?;
        }
        if self.same_version {
            write!(
                f,
                "; the comment names the same version as before, but the commit is another one"
            )?;
        }
        if self.commit {
            write!(
                f,
                ". plumb did not check that a commit is the version in the comment, or that it is from this repository: GitHub also takes one from a fork"
            )?;
        }
        Ok(())
    }
}

// ------------------------------------------------------------- versions

/// `1.2.3`, `1.2.3-beta.1`, `1.2.3+build`, with any count of numbers.
fn is_version(text: &str) -> bool {
    let (numbers, label) = match text.find(['-', '+']) {
        Some(at) => (&text[..at], Some(&text[at + 1..])),
        None => (text, None),
    };
    numbers
        .split('.')
        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        && label.is_none_or(|label| !label.is_empty() && is_plain(label))
}

/// Without anything that could be an expression or the start of something else.
fn is_plain(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// Whether both are versions of a package, and the new one is not lower.
fn is_update(old: &str, new: &str) -> bool {
    let is_literal = |text: &str| {
        // `[1.0]` is exactly this version.
        let exact = text.strip_prefix('[').and_then(|t| t.strip_suffix(']'));
        is_version(exact.unwrap_or(text))
    };
    is_literal(old)
        && is_literal(new)
        && compare_versions(old, new).is_some_and(|order| order != Ordering::Greater)
}

// -------------------------------------------------------------- actions

/// A line `uses: owner/name/path@reference # comment`.
#[derive(Debug, PartialEq, Eq)]
struct Uses<'a> {
    /// Everything before the name, with the quote.
    start: &'a str,
    name: &'a str,
    reference: &'a str,
    comment: Option<&'a str>,
}

impl<'a> Uses<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        // For YAML some of the others end a line, and with it a comment.
        if line.contains(|c: char| c.is_whitespace() && !matches!(c, ' ' | '\t')) {
            return None;
        }
        let key = line.trim_start_matches(' ');
        let key = match key.strip_prefix("- ") {
            Some(rest) => rest.trim_start_matches(' '),
            None => key,
        };
        let value = key.strip_prefix("uses:")?;
        let name = value.trim_start_matches(' ');
        if name.len() == value.len() {
            return None;
        }
        let quote = name.chars().next().filter(|c| matches!(c, '"' | '\''));
        let name = quote.map_or(name, |_| &name[1..]);
        let start = &line[..line.len() - name.len()];

        let (name, rest) = name.split_once('@')?;
        // Not `./local` and not `docker://image`.
        let is_name = name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name.contains('/')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/'));
        let end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || "._-+/".contains(c)))
            .unwrap_or(rest.len());
        let (reference, rest) = rest.split_at(end);
        if !is_name || reference.is_empty() {
            return None;
        }
        let rest = match quote {
            Some(quote) => rest.strip_prefix(quote)?,
            None => rest,
        };
        let text = rest.trim_matches([' ', '\t']);
        let comment = match text.strip_prefix('#') {
            // Without a space it is no comment.
            Some(comment) if rest.len() > rest.trim_start().len() => Some(comment.trim()),
            None if text.is_empty() => None,
            _ => return None,
        };
        Some(Uses {
            start,
            name,
            reference,
            comment,
        })
    }

    /// The version that the reference or the comment names.
    fn version(&self) -> Option<&'a str> {
        match Kind::of(self.reference) {
            Kind::Version => Some(self.reference),
            _ => self
                .comment?
                .split_whitespace()
                .find_map(|word| Some(version_word(word)?.1)),
        }
    }

    fn label(&self) -> String {
        match (Kind::of(self.reference), self.version()) {
            (Kind::Commit, Some(version)) => format!("{version} ({})", &self.reference[..7]),
            (Kind::Commit, None) => self.reference[..7].to_string(),
            _ => self.reference.to_string(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Commit,
    /// A tag, as far as the name tells.
    Version,
    /// A branch, or a tag that is not named like a version.
    Other,
}

impl Kind {
    fn of(reference: &str) -> Self {
        let is_hash =
            matches!(reference.len(), 40 | 64) && reference.bytes().all(|b| b.is_ascii_hexdigit());
        if is_hash {
            Kind::Commit
        } else if is_version(without_v(reference)) {
            Kind::Version
        } else {
            Kind::Other
        }
    }
}

fn without_v(text: &str) -> &str {
    text.strip_prefix(['v', 'V']).unwrap_or(text)
}

/// A word of a comment that is a version, in two parts: `v4.1.0`, `tag=v4.1.0`.
fn version_word(word: &str) -> Option<(&str, &str)> {
    let version = word.strip_prefix("tag=").unwrap_or(word);
    let start = &word[..word.len() - version.len()];
    is_version(without_v(version)).then_some((start, version))
}

/// A comment can have a meaning for other tools. It may only get another
/// version, or become one.
fn is_comment_kept(old: Option<&str>, new: Option<&str>) -> bool {
    if old == new {
        return true;
    }
    let words = |text: Option<&'_ str>| -> Vec<String> {
        let words = text.unwrap_or_default().split_whitespace();
        words
            .map(|word| match version_word(word) {
                // A space cannot be in a word.
                Some((start, _)) => format!("{start} "),
                None => word.to_string(),
            })
            .collect()
    };
    let new_words = words(new);
    let is_version = matches!(&new_words[..], [word] if word.ends_with(' '));
    is_version || !new_words.is_empty() && new_words == words(old)
}

/// Whether a version of an action is lower. Nothing if it cannot be compared.
fn is_lower(old: &str, new: &str) -> Option<bool> {
    let numbers = |text: &str| -> Option<Vec<u64>> {
        let numbers = text.split(['-', '+']).next()?.split('.');
        numbers.map(|n| n.parse().ok()).collect()
    };
    let (old, new) = (without_v(old), without_v(new));
    let (a, b) = (numbers(old)?, numbers(new)?);
    if a.len() == b.len() {
        return Some(compare_versions(old, new)? == Ordering::Greater);
    }
    // `v4` can be any `v4.x`, so only the numbers count that both have.
    let shared = a.len().min(b.len());
    Some(b[..shared] < a[..shared])
}

fn actions(old: &str, new: &str) -> Option<Changed> {
    let (old, new): (Vec<&str>, Vec<&str>) = (old.split('\n').collect(), new.split('\n').collect());
    if old.len() != new.len() {
        return None;
    }
    let mut changed = Changed::default();
    for (old, new) in old.into_iter().zip(new).filter(|(old, new)| old != new) {
        let (old, new) = (Uses::parse(old)?, Uses::parse(new)?);
        // Only the spaces.
        if (old.reference, old.comment) == (new.reference, new.comment) {
            return None;
        }
        let kinds = (Kind::of(old.reference), Kind::of(new.reference));
        let is_same_action = old.start == new.start && old.name == new.name;
        let is_as_strict = kinds.1 == Kind::Commit || kinds == (Kind::Version, Kind::Version);
        if !is_same_action || !is_as_strict || !is_comment_kept(old.comment, new.comment) {
            return None;
        }
        if let (Some(before), Some(after)) = (old.version(), new.version()) {
            if is_lower(before, after)? {
                return None;
            }
            // `v4` is moved with every release, `v4.1.0` is not.
            let is_full = after.split('.').count() > 2;
            changed.same_version |= kinds == (Kind::Commit, Kind::Commit)
                && old.reference != new.reference
                && before == after
                && is_full;
        }
        changed.commit |= kinds.1 == Kind::Commit;
        changed.add(new.name, &old.label(), &new.label());
    }
    Some(changed)
}

// ------------------------------------------------- tools and packages

/// A version in a text.
struct Place {
    at: Range<usize>,
    name: String,
    /// A label such as `preview1`, which has no order.
    is_label: bool,
}

/// Compares two texts that have to be the same but for the versions at these
/// places. Gives the numbers of the places with another version.
fn updated(old: (&str, &[Place]), new: (&str, &[Place])) -> Option<Vec<usize>> {
    let rest = |(text, places): (&str, &[Place])| -> Option<Vec<String>> {
        let mut parts = Vec::new();
        let mut end = 0;
        for place in places {
            parts.push(text.get(end..place.at.start)?.to_string());
            end = place.at.end;
        }
        parts.push(text.get(end..)?.to_string());
        Some(parts)
    };
    if rest(old)? != rest(new)? {
        return None;
    }
    let mut all = Vec::new();
    for (i, (a, b)) in old.1.iter().zip(new.1).enumerate() {
        let (before, after) = (&old.0[a.at.clone()], &new.0[b.at.clone()]);
        if before == after {
            continue;
        }
        let is_fine = match b.is_label {
            true => is_plain(before) && is_plain(after),
            false => is_update(before, after),
        };
        if !is_fine {
            return None;
        }
        all.push(i);
    }
    Some(all)
}

fn tools(old: &str, new: &str) -> Option<Changed> {
    let ((old_tools, a), (new_tools, b)) = (tool_versions(old)?, tool_versions(new)?);
    updated((old, &a), (new, &b))?;
    let mut changed = Changed::default();
    for (name, version) in &new_tools {
        let before = old_tools.get(name)?;
        if before != version {
            changed.add(name, before, version);
        }
    }
    Some(changed)
}

/// The tools in a manifest with their versions, and where these are. Nothing if
/// the text and what a JSON parser makes of it do not agree, for example if a
/// name is there twice.
fn tool_versions(text: &str) -> Option<(BTreeMap<String, String>, Vec<Place>)> {
    const KEY: &str = "\"version\"";
    let json: serde_json::Value = serde_json::from_str(text).ok()?;
    let tools = json.get("tools")?.as_object()?.iter();
    let tools: BTreeMap<String, String> = tools
        .map(|(name, tool)| Some((name.clone(), tool.get("version")?.as_str()?.to_string())))
        .collect::<Option<_>>()?;

    let mut places = Vec::new();
    for (at, _) in text.match_indices(KEY) {
        let rest = text[at + KEY.len()..].trim_start();
        // The manifest has a version of its own, which is a number.
        let value = rest
            .strip_prefix(':')
            .and_then(|rest| rest.trim_start().strip_prefix('"'));
        if let Some(value) = value {
            let start = text.len() - value.len();
            places.push(Place {
                at: start..start + value.find('"')?,
                name: String::new(),
                is_label: false,
            });
        }
    }
    (places.len() == tools.len()).then_some((tools, places))
}

/// Properties with the version of the project itself.
const OWN_VERSION: [&str; 7] = [
    "AssemblyVersion",
    "FileVersion",
    "InformationalVersion",
    "PackageVersion",
    "Version",
    "VersionPrefix",
    VERSION_SUFFIX,
];
const VERSION_SUFFIX: &str = "VersionSuffix";

fn msbuild(old: &str, new: &str) -> Option<Changed> {
    let (a, b) = (msbuild_versions(old)?, msbuild_versions(new)?);
    let mut changed = Changed::default();
    for i in updated((old, &a), (new, &b))? {
        let shown = |text: &str, place: &Place| match &text[place.at.clone()] {
            "" => "nothing".to_string(),
            version => version.to_string(),
        };
        changed.add(&b[i].name, &shown(old, &a[i]), &shown(new, &b[i]));
    }
    Some(changed)
}

fn msbuild_versions(text: &str) -> Option<Vec<Place>> {
    let document = roxmltree::Document::parse(text).ok()?;
    let is = |node: &roxmltree::Node, names: &[&str]| {
        let tag = node.tag_name().name();
        node.is_element() && names.iter().any(|name| name.eq_ignore_ascii_case(tag))
    };
    const VERSION: [&str; 2] = ["Version", "VersionOverride"];
    let mut places = Vec::new();
    for node in document.descendants().filter(|node| node.is_element()) {
        let Some(parent) = node.parent_element() else {
            continue;
        };
        let package = |node: &roxmltree::Node| -> Option<String> {
            item_kind(node.tag_name().name())?;
            let name = node.attribute("Include").or(node.attribute("Update"))?;
            node.parent_element()
                .filter(|group| is(group, &["ItemGroup"]))
                .map(|_| name.to_string())
        };
        if let Some(name) = package(&node) {
            let versions = node
                .attributes()
                .filter(|a| VERSION.iter().any(|v| v.eq_ignore_ascii_case(a.name())));
            places.extend(versions.map(|a| Place {
                at: a.range_value(),
                name: name.clone(),
                is_label: false,
            }));
        } else if let Some(name) = package(&parent).filter(|_| is(&node, &VERSION)) {
            places.extend(content(text, &node).map(|at| Place {
                at,
                name,
                is_label: false,
            }));
        } else if is(&node, &OWN_VERSION) && is(&parent, &["PropertyGroup"]) {
            places.extend(content(text, &node).map(|at| Place {
                at,
                name: format!("<{}>", node.tag_name().name()),
                is_label: is(&node, &[VERSION_SUFFIX]),
            }));
        }
    }
    places.sort_by_key(|place| place.at.start);
    Some(places)
}

/// Where the text between the tags of an element is. Nothing if there is more
/// than text in it.
fn content(text: &str, node: &roxmltree::Node) -> Option<Range<usize>> {
    let mut children = node.children();
    match (children.next(), children.next()) {
        (Some(child), None) if child.is_text() => Some(child.range()),
        (None, _) => {
            // `<A></A>`, but not `<A/>`.
            let at = node.range().start + text.get(node.range())?.rfind("</")?;
            Some(at..at)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_uses() {
        let uses = |line| Uses::parse(line).map(|u| (u.start, u.name, u.reference, u.comment));
        assert_eq!(
            uses("  - uses: a/b/c.yml@v1  # v1.2 "),
            Some(("  - uses: ", "a/b/c.yml", "v1", Some("v1.2")))
        );
        assert_eq!(
            uses("    uses: 'a/b@main'"),
            Some(("    uses: '", "a/b", "main", None))
        );
        for line in [
            "uses:a/b@v1",
            "uses: a/b",
            "uses: a@v1",
            "uses: a/b@",
            "uses: 'a/b@v1",
            "uses: \"a/b@v1'",
            "uses: a/b@v1 c",
            "uses: a/b@v1#c",
            "uses: ./a@v1",
            "uses: docker://a/b@v1",
            "uses: ${{ x }}/b@v1",
            "# uses: a/b@v1",
            "name: uses: a/b@v1",
            "- - uses: a/b@v1",
            "uses: a/b@v1 # v1\r- run: x",
            "uses: a/b@v1 # v1\u{2028}",
            "uses: a/b@v1 # v1\u{85}",
        ] {
            assert_eq!(uses(line), None, "{line}");
        }
    }

    #[test]
    fn knows_versions() {
        for text in ["1", "1.2.3.4", "1.0-rc.1", "1.0+a-b"] {
            assert!(is_version(text), "{text}");
        }
        for text in [
            "", ".", "1.", "1..2", "v1", "1.*", "1.0-", "1.0-$(A)", "1.0 ", "a",
        ] {
            assert!(!is_version(text), "{text}");
        }
        for (old, new, lower) in [
            ("v1", "v2", false),
            ("2.0.0", "1.9.9", true),
            ("v1.2.3", "v1", false),
            ("v1", "v1.0.0", false),
            ("v1.0.0-rc.1", "v1.0.0", false),
            ("v1.0.0", "v1.0.0-rc.1", true),
            ("v1.0.0-rc.2", "v1.0.0-rc.1", true),
            ("v4.1", "v4.1-beta", true),
        ] {
            assert_eq!(is_lower(old, new), Some(lower), "{old} {new}");
        }
        assert_eq!(is_lower("v1", "v99999999999999999999"), None);
    }

    #[test]
    fn an_unchanged_version_is_nothing_to_report() {
        let line = "uses: a/b@v1";
        let workflow = ".github/workflows/";
        assert_eq!(describe(workflow, "a.yml", line, line), None);
        // Only the line endings.
        let (unix, windows) = ("a: b\n", "a: b\r\n");
        assert_eq!(describe(workflow, "a.yml", unix, windows), None);
    }

    #[test]
    fn every_tool_has_one_version() {
        let count = |text: &str| tool_versions(text).map(|(tools, _)| tools.len());
        let two = r#"{"version":1,"tools":{"a":{"version":"1.0"},"b":{"commands":["version"],"version" : "1.0"}}}"#;
        assert_eq!(count(two), Some(2));
        assert_eq!(count(r#"{"tools":{"a":{"version":1}}}"#), None);
        assert_eq!(
            count(r#"{"tools":{"a":{"version":"1","version":"2"}}}"#),
            None
        );
        assert_eq!(count(r#"{"version":1}"#), None);
    }
}
