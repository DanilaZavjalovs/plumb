//! Rule `nuget-package`: new or changed NuGet package references.
//!
//! For every changed project or MSBuild file (`.csproj`, `.fsproj`, `.vbproj`,
//! `.sqlproj`, `.proj`, each also with `.user` behind it, `.props`, `.targets`)
//! the package items are read from the working tree and from the merge-base
//! commit and compared. Reported:
//!
//! | situation                                         | severity |
//! |---------------------------------------------------|----------|
//! | package is in the policy's `[nuget] block`        | error    |
//! | package ID has non-ASCII characters               | error    |
//! | new package that looks like a popular one         | warning  |
//! | new package not used anywhere else in the repo    | warning  |
//! | new item whose name is an expression (`$(Foo)`)   | warning  |
//! | floating version (`1.*`)                          | warning  |
//! | version downgrade                                 | warning  |
//! | new package that is allowed or already used       | info     |
//! | version upgrade or other version change           | info     |
//!
//! Removed packages are not reported. Names and versions that come from
//! MSBuild properties (`$(Foo)`) are not resolved but compared as text.

use super::lookalike::Lookalikes;
use super::Rule;
use crate::finding::{Finding, Severity};
use crate::git::{ChangeSet, Status};
use crate::policy::Nuget;
use anyhow::Result;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

const RULE: &str = "nuget-package";

/// MSBuild item types that name a NuGet package.
const ITEM_KINDS: [&str; 4] = [
    "PackageReference",
    "PackageVersion",
    "GlobalPackageReference",
    PACKAGE_DOWNLOAD,
];

/// Only downloads the package. Takes exact versions (`[1.0]`), several of
/// them separated by `;` or in several items for the same package.
const PACKAGE_DOWNLOAD: &str = "PackageDownload";

#[derive(Debug, Clone)]
struct Package {
    /// One of [`ITEM_KINDS`], in canonical spelling.
    kind: &'static str,
    id: String,
    /// `id` is not a name but an MSBuild expression that gives the name.
    expression: bool,
    version: Option<String>,
    /// Conditions of the item and of its `ItemGroup`. The same package may
    /// legitimately appear several times under different conditions.
    condition: String,
    line: u32,
}

#[derive(Debug)]
enum Change {
    Added(Package),
    Changed {
        package: Package,
        old_version: Option<String>,
    },
}

impl Change {
    fn package(&self) -> &Package {
        match self {
            Change::Added(p) => p,
            Change::Changed { package, .. } => package,
        }
    }
}

fn is_candidate(path: &str) -> bool {
    const PROJECTS: [&str; 5] = [".csproj", ".fsproj", ".vbproj", ".sqlproj", ".proj"];
    let path = path.to_ascii_lowercase();
    let is_one_of = |path: &str, all: &[&str]| all.iter().any(|ext| path.ends_with(ext));
    // MSBuild reads `App.csproj.user` as a part of `App.csproj`.
    let project = path.strip_suffix(".user").unwrap_or(&path);
    is_one_of(project, &PROJECTS) || is_one_of(&path, &[".props", ".targets"])
}

pub(super) fn item_kind(tag: &str) -> Option<&'static str> {
    ITEM_KINDS.into_iter().find(|k| k.eq_ignore_ascii_case(tag))
}

fn child_text(node: &roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    let child = node
        .children()
        .find(|c| c.is_element() && c.tag_name().name().eq_ignore_ascii_case(name))?;
    let text = child.text()?.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Decodes `%XX` as MSBuild does: once, and only before two hexadecimal
/// digits, which are the number of one character.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('%') {
        out.push_str(before);
        let digits = after
            .get(..2)
            .filter(|d| d.bytes().all(|b| b.is_ascii_hexdigit()));
        match digits.and_then(|d| u8::from_str_radix(d, 16).ok()) {
            Some(number) => {
                out.push(char::from(number));
                rest = &after[2..];
            }
            None => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Whether MSBuild computes the text: properties, item lists and metadata.
/// An escaped `%24(Foo)` is not an expression.
fn is_expression(text: &str) -> bool {
    ["$(", "@(", "%("].iter().any(|start| text.contains(start))
}

/// What NuGet gets for a name or a version: decoded, then without the spaces
/// around it. `None` if nothing is left.
fn value(text: &str) -> Option<String> {
    let text = unescape(text);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// Metadata of an item, written as an attribute or as a child element.
fn metadata(node: &roxmltree::Node<'_, '_>, name: &str) -> Option<String> {
    node.attribute(name)
        .and_then(value)
        .or_else(|| value(&child_text(node, name)?))
}

/// Entries of an MSBuild list (`A; B;`), trimmed, without empty ones.
fn list_entries(list: &str) -> impl Iterator<Item = &str> {
    list.split(';').map(str::trim).filter(|s| !s.is_empty())
}

/// The versions of both lists as one list, each once and sorted as text, so
/// that a different order in the file is not a change.
fn merge_versions(a: Option<&str>, b: Option<&str>) -> Option<String> {
    let mut all: Vec<&str> = a.into_iter().chain(b).flat_map(list_entries).collect();
    all.sort_unstable();
    all.dedup();
    (!all.is_empty()).then(|| all.join(";"))
}

/// Extracts package items from an MSBuild XML file.
/// Item types are matched case-insensitively, as MSBuild does.
fn parse_packages(xml: &str) -> Result<Vec<Package>, roxmltree::Error> {
    // Project files very often start with a UTF-8 byte order mark.
    let text = xml.trim_start_matches('\u{feff}');
    let doc = roxmltree::Document::parse(text)?;
    let mut out = Vec::new();

    for node in doc.descendants().filter(|n| n.is_element()) {
        let Some(kind) = item_kind(node.tag_name().name()) else {
            continue;
        };
        // `Update` adjusts an item declared elsewhere; it still names a package.
        let Some(ids) = node
            .attribute("Include")
            .or_else(|| node.attribute("Update"))
        else {
            continue;
        };

        // NuGet uses `VersionOverride` even if there is a `Version` next to it.
        let version = metadata(&node, "VersionOverride").or_else(|| metadata(&node, "Version"));

        let own = node
            .attribute("Condition")
            .map(|c| c.trim().to_string())
            .unwrap_or_default();
        let group = node
            .parent()
            .filter(|p| p.is_element())
            .and_then(|p| p.attribute("Condition").map(|c| c.trim().to_string()))
            .unwrap_or_default();

        // MSBuild reads `A;B` as two items with the same metadata. It splits
        // first and decodes then, so `A%3BB` is one name.
        let mut cut = false;
        for entry in list_entries(ids) {
            let expression = is_expression(entry);
            // A `;` inside a function (`$(X.Replace(';', '.'))`) cuts it in
            // two. No package name has these characters, so this is the rest.
            if cut && !expression && entry.contains(['(', ')', '\'', '"', '`']) {
                continue;
            }
            cut |= expression && entry.matches('(').count() > entry.matches(')').count();
            let id = match expression {
                true => entry.to_string(),
                false => match value(entry) {
                    Some(name) => name,
                    None => continue,
                },
            };
            let mut item = Package {
                kind,
                id,
                expression,
                version: version.clone(),
                condition: format!("{group}|{own}"),
                line: doc.text_pos_at(node.range().start).row,
            };
            if kind == PACKAGE_DOWNLOAD {
                let same = out.iter_mut().find(|p: &&mut Package| key(p) == key(&item));
                if let Some(same) = same {
                    same.version = merge_versions(same.version.as_deref(), version.as_deref());
                    continue;
                }
                item.version = merge_versions(None, version.as_deref());
            }
            out.push(item);
        }
    }
    Ok(out)
}

fn key(p: &Package) -> (&'static str, String, String) {
    (p.kind, p.id.to_lowercase(), p.condition.clone())
}

/// Items in `new` that are absent from `old`, or present with another version.
fn diff_packages(old: &[Package], new: Vec<Package>) -> Vec<Change> {
    let before: HashMap<_, _> = old.iter().map(|p| (key(p), p.version.clone())).collect();
    let mut changes = Vec::new();
    for p in new {
        match before.get(&key(&p)) {
            None => changes.push(Change::Added(p)),
            Some(old_version) if *old_version != p.version => changes.push(Change::Changed {
                old_version: old_version.clone(),
                package: p,
            }),
            Some(_) => {}
        }
    }
    changes
}

/// `1.2.3`, `1.2.3.4`, `1.2.3-beta.1`, `1.2.3+build` and the exact form
/// `[1.2.3]`. Ranges (`[1.0,2.0)`), floating versions and MSBuild properties
/// give `None`.
fn parse_version(v: &str) -> Option<([u64; 4], Option<String>)> {
    let v = v.trim();
    let exact = v.strip_prefix('[').and_then(|v| v.strip_suffix(']'));
    let v = exact.unwrap_or(v).trim().split('+').next()?;
    let (nums, pre) = match v.split_once('-') {
        Some((n, p)) => (n, Some(p.to_ascii_lowercase())),
        None => (v, None),
    };
    let parts = nums
        .split('.')
        .map(|s| s.parse::<u64>().ok())
        .collect::<Option<Vec<u64>>>()?;
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    let mut out = [0u64; 4];
    out[..parts.len()].copy_from_slice(&parts);
    Some((out, pre))
}

/// Order of two pre-release identifiers (already lower-case), by SemVer 2.0:
/// numbers compare as numbers and sort before text.
fn compare_identifiers(a: &str, b: &str) -> Ordering {
    let is_number = |s: &str| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit());
    match (is_number(a), is_number(b)) {
        (true, true) => {
            // Compared as digits, so no number is too long.
            let (a, b) = (a.trim_start_matches('0'), b.trim_start_matches('0'));
            a.len().cmp(&b.len()).then_with(|| a.cmp(b))
        }
        (true, false) => Ordering::Less,
        (false, true) => Ordering::Greater,
        (false, false) => a.cmp(b),
    }
}

/// Order of two pre-release labels: identifier by identifier; when one label
/// is the beginning of the other, the shorter one is lower.
fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.split('.'), b.split('.'));
    loop {
        let order = match (a.next(), b.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => Ordering::Less,
            (Some(_), None) => Ordering::Greater,
            (Some(x), Some(y)) => compare_identifiers(x, y),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

/// Version order as in NuGet: numeric parts first, a release sorts after its
/// pre-releases, pre-release labels follow SemVer 2.0 and ignore case.
///
/// For lists (`[1.0];[2.0]`) the order is only clear when exactly one version
/// was replaced by another.
pub(super) fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    fn only_in<'a>(x: &'a str, y: &str) -> Vec<&'a str> {
        list_entries(x)
            .filter(|v| !list_entries(y).any(|w| w == *v))
            .collect()
    }
    match (&only_in(a, b)[..], &only_in(b, a)[..]) {
        ([], []) => Some(Ordering::Equal),
        ([x], [y]) => compare_single_versions(x, y),
        _ => None,
    }
}

fn compare_single_versions(a: &str, b: &str) -> Option<Ordering> {
    let (an, ap) = parse_version(a)?;
    let (bn, bp) = parse_version(b)?;
    Some(an.cmp(&bn).then_with(|| match (&ap, &bp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => compare_prerelease(x, y),
    }))
}

fn describe(version: Option<&str>) -> String {
    match version {
        Some(v) => format!(" {v}"),
        None => " (version set elsewhere)".to_string(),
    }
}

/// One thing worth saying about a change.
struct Verdict {
    severity: Severity,
    code: &'static str,
    /// Defaults to the package ID.
    subject: Option<String>,
    message: String,
}

fn lowered(ids: &[String]) -> HashSet<String> {
    ids.iter().map(|s| s.trim().to_lowercase()).collect()
}

pub struct NugetPackages {
    allow: HashSet<String>,
    block: HashSet<String>,
    lookalikes: Lookalikes,
}

impl NugetPackages {
    pub fn new(cfg: &Nuget) -> Self {
        Self {
            allow: lowered(&cfg.allow),
            block: lowered(&cfg.block),
            lookalikes: Lookalikes::bundled().with_extra(&cfg.watch),
        }
    }

    /// What is worth saying about one change. `known` holds the lower-cased
    /// IDs of packages that already existed anywhere in the repo at the base.
    fn judge(&self, change: &Change, known: &HashSet<String>) -> Vec<Verdict> {
        let pkg = change.package();
        let id = pkg.id.as_str();
        let lower = id.to_lowercase();
        let allowed = self.allow.contains(&lower);
        let mut out: Vec<Verdict> = Vec::new();
        let mut say =
            |severity: Severity, code: &'static str, subject: Option<String>, message: String| {
                out.push(Verdict {
                    severity,
                    code,
                    subject,
                    message,
                });
            };

        // Identity: at most one of these applies; the first match wins.
        if self.block.contains(&lower) {
            say(
                Severity::Error,
                "nuget.blocked",
                None,
                format!("package `{id}` is blocked by policy ([nuget] block)"),
            );
        } else if !id.is_ascii() && !allowed {
            say(
                Severity::Error,
                "nuget.non-ascii",
                None,
                format!(
                    "package id `{id}` ({}) contains non-ASCII characters: possible look-alike of a real package",
                    id.escape_default()
                ),
            );
        } else if let Change::Added(_) = change {
            let ver = describe(pkg.version.as_deref());
            if pkg.expression && !allowed {
                say(
                    Severity::Warning,
                    "nuget.unresolved-name",
                    None,
                    format!(
                        "the package name `{id}`{ver} could not be determined, because MSBuild computes it: it was not compared with [nuget] block or with popular packages; check it before merging"
                    ),
                );
            } else if allowed || known.contains(&lower) {
                let (code, why) = if allowed {
                    ("nuget.new-allowed", "approved in [nuget] allow")
                } else {
                    (
                        "nuget.new-known",
                        "already used elsewhere in this repository",
                    )
                };
                say(
                    Severity::Info,
                    code,
                    None,
                    format!("package `{id}`{ver} added ({why})"),
                );
            } else if let Some(m) = self.lookalikes.find_match(id) {
                say(
                    Severity::Warning,
                    m.how.code(),
                    Some(format!("{id} ~ {}", m.popular)),
                    format!(
                        "new package `{id}`{ver} looks like the popular package `{}` ({}): check on nuget.org that it is the one you mean, or add it to [nuget] allow",
                        m.popular,
                        m.how.describe()
                    ),
                );
            } else {
                say(
                    Severity::Warning,
                    "nuget.new-package",
                    None,
                    format!(
                        "new package `{id}`{ver}: not used anywhere else in this repository; check it before merging"
                    ),
                );
            }
        }

        // Version: independent of identity.
        if let Some(v) = pkg.version.as_deref() {
            if v.contains('*') {
                say(
                    Severity::Warning,
                    "nuget.floating",
                    None,
                    format!(
                        "`{id}` uses the floating version `{v}`: builds are not reproducible and new releases are picked up automatically"
                    ),
                );
            }
        }
        if let Change::Changed { old_version, .. } = change {
            let old = old_version.as_deref();
            let new = pkg.version.as_deref();
            let (severity, code, verb) = match (old, new) {
                (Some(o), Some(n)) => match compare_versions(o, n) {
                    Some(Ordering::Greater) => (Severity::Warning, "nuget.downgrade", "downgraded"),
                    Some(Ordering::Less) => (Severity::Info, "nuget.upgrade", "upgraded"),
                    _ => (Severity::Info, "nuget.changed", "changed"),
                },
                _ => (Severity::Info, "nuget.changed", "changed"),
            };
            say(
                severity,
                code,
                None,
                format!(
                    "`{id}` {verb} {} -> {}",
                    old.unwrap_or("(none)"),
                    new.unwrap_or("(none)")
                ),
            );
        }

        out
    }
}

/// IDs of every package referenced anywhere in the repository at the base
/// commit. Used to tell "new to this repo" from "new to this project".
/// `parsed` holds the files that have been read already, by path.
fn packages_at_base(
    changes: &ChangeSet,
    parsed: &HashMap<&str, Vec<Package>>,
) -> Result<HashSet<String>> {
    let mut known = HashSet::new();
    let mut add = |packages: &[Package]| {
        known.extend(packages.iter().map(|p| p.id.to_lowercase()));
    };
    for path in changes.files_at_base().filter(|p| is_candidate(p)) {
        match parsed.get(path) {
            Some(packages) => add(packages),
            None => {
                let text = changes.read_old(path)?.unwrap_or_default();
                add(&parse_packages(&text).unwrap_or_default());
            }
        }
    }
    Ok(known)
}

impl Rule for NugetPackages {
    fn check(&self, changes: &ChangeSet) -> Result<Vec<Finding>> {
        let mut out = Vec::new();
        let mut per_file: Vec<(String, Vec<Change>)> = Vec::new();
        let mut at_base: HashMap<&str, Vec<Package>> = HashMap::new();

        for file in &changes.files {
            if file.status == Status::Deleted || !is_candidate(&file.path) {
                continue;
            }
            let Some(text) = changes.read_new(&file.path)? else {
                continue;
            };
            let new = match parse_packages(&text) {
                Ok(p) => p,
                Err(e) => {
                    out.push(Finding::new(
                        RULE,
                        "nuget.parse-error",
                        Severity::Warning,
                        file.path.clone(),
                        None,
                        None,
                        format!(
                            "cannot parse this file as XML, so its package changes were not checked: {e}"
                        ),
                    ));
                    continue;
                }
            };
            let old = if file.status == Status::Added {
                Vec::new()
            } else {
                match changes.read_old(&file.path)? {
                    // A base version that does not parse counts as "no packages":
                    // everything is then reported, which is the safe direction.
                    Some(text) => parse_packages(&text).unwrap_or_default(),
                    None => Vec::new(),
                }
            };
            let found = diff_packages(&old, new);
            at_base.insert(&file.path, old);
            if !found.is_empty() {
                per_file.push((file.path.clone(), found));
            }
        }

        // The repo-wide scan is only needed to classify new packages.
        let any_added = per_file
            .iter()
            .any(|(_, found)| found.iter().any(|c| matches!(c, Change::Added(_))));
        let known = if any_added {
            packages_at_base(changes, &at_base)?
        } else {
            HashSet::new()
        };

        for (path, found) in &per_file {
            for change in found {
                for v in self.judge(change, &known) {
                    let subject = v.subject.or_else(|| Some(change.package().id.clone()));
                    out.push(Finding::new(
                        RULE,
                        v.code,
                        v.severity,
                        path.clone(),
                        Some(change.package().line),
                        subject,
                        v.message,
                    ));
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSPROJ: &str = r#"<Project Sdk="Microsoft.NET.Sdk">
  <ItemGroup>
    <PackageReference Include="Newtonsoft.Json" Version="13.0.1" />
    <PackageReference Include="Serilog">
      <Version>3.1.1</Version>
    </PackageReference>
    <packagereference Include="Dapper" />
  </ItemGroup>
  <ItemGroup Condition="'$(TargetFramework)' == 'net8.0'">
    <PackageReference Include="Polly" Version="8.0.0" />
  </ItemGroup>
</Project>
"#;

    fn parse(xml: &str) -> Vec<Package> {
        parse_packages(xml).unwrap()
    }

    #[test]
    fn unescapes_like_msbuild() {
        for (text, want) in [
            ("%45vil%2EPkg", "Evil.Pkg"),
            ("%4a%4A", "JJ"),
            ("%2545", "%45"),
            ("%E9%c3", "\u{e9}\u{c3}"),
            ("100%", "100%"),
            ("%4", "%4"),
            ("%%41%G1%+1", "%A%G1%+1"),
            ("%\u{e9}%\u{20ac}", "%\u{e9}%\u{20ac}"),
            ("", ""),
        ] {
            assert_eq!(unescape(text), want, "{text}");
        }
        assert_eq!(value(" %20A.B%A0 ").as_deref(), Some("A.B"));
        assert_eq!(value("%20"), None);
    }

    fn pkg(id: &str, version: Option<&str>) -> Package {
        Package {
            kind: "PackageReference",
            id: id.to_string(),
            expression: false,
            version: version.map(String::from),
            condition: String::new(),
            line: 1,
        }
    }

    fn checker(allow: &[&str], block: &[&str]) -> NugetPackages {
        NugetPackages::new(&Nuget {
            allow: allow.iter().map(|s| s.to_string()).collect(),
            block: block.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        })
    }

    fn judged(c: &NugetPackages, change: Change, known: &[&str]) -> Vec<Verdict> {
        let known: HashSet<String> = known.iter().map(|s| s.to_lowercase()).collect();
        c.judge(&change, &known)
    }

    fn added(id: &str, version: Option<&str>) -> Change {
        Change::Added(pkg(id, version))
    }

    fn changed(id: &str, old: &str, new: &str) -> Change {
        Change::Changed {
            package: pkg(id, Some(new)),
            old_version: Some(old.to_string()),
        }
    }

    // ---- parsing ----

    #[test]
    fn parses_attribute_and_element_versions() {
        let p = parse(CSPROJ);
        assert_eq!(p.len(), 4);
        assert_eq!(p[0].id, "Newtonsoft.Json");
        assert_eq!(p[0].version.as_deref(), Some("13.0.1"));
        assert_eq!(p[0].line, 3);
        assert_eq!(p[1].id, "Serilog");
        assert_eq!(p[1].version.as_deref(), Some("3.1.1"));
        // Item type is matched case-insensitively; no version in this file.
        assert_eq!(p[2].id, "Dapper");
        assert_eq!(p[2].version, None);
        assert!(p[3].condition.contains("net8.0"));
    }

    #[test]
    fn tolerates_byte_order_mark_and_other_items() {
        let xml = format!("\u{feff}{CSPROJ}");
        assert_eq!(parse(&xml).len(), 4);
        let other = r#"<Project><ItemGroup><Reference Include="System.Xml" /><Compile Include="a.cs" /></ItemGroup></Project>"#;
        assert!(parse(other).is_empty());
    }

    #[test]
    fn parses_central_package_management_files() {
        let xml = r#"<Project>
  <PropertyGroup><ManagePackageVersionsCentrally>true</ManagePackageVersionsCentrally></PropertyGroup>
  <ItemGroup>
    <PackageVersion Include="Dapper" Version="2.1.35" />
    <GlobalPackageReference Include="StyleCop.Analyzers" Version="1.1.118" />
  </ItemGroup>
</Project>"#;
        let p = parse(xml);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].kind, "PackageVersion");
        assert_eq!(p[1].kind, "GlobalPackageReference");
    }

    #[test]
    fn splits_item_lists() {
        let p = parse(
            r#"<Project><ItemGroup>
<PackageReference Include="A;B" Version="1.0" />
<PackageReference Update=" C ; ; D;" Version="2.0" />
</ItemGroup></Project>"#,
        );
        let got: Vec<_> = p
            .iter()
            .map(|p| (p.id.as_str(), p.version.as_deref(), p.line))
            .collect();
        assert_eq!(
            got,
            [
                ("A", Some("1.0"), 2),
                ("B", Some("1.0"), 2),
                ("C", Some("2.0"), 3),
                ("D", Some("2.0"), 3),
            ]
        );
    }

    #[test]
    fn version_override_wins_over_version() {
        let p = parse(
            r#"<Project><ItemGroup>
<PackageReference Include="A" Version="1.0" VersionOverride="2.0" />
<PackageReference Include="B" Version="1.0"><VersionOverride>2.0</VersionOverride></PackageReference>
<PackageReference Include="C" VersionOverride="2.0"><Version>1.0</Version></PackageReference>
<PackageReference Include="D" VersionOverride="2.0" />
<PackageReference Include="E" Version="1.0" VersionOverride="" />
</ItemGroup></Project>"#,
        );
        let got: Vec<_> = p.iter().map(|p| p.version.as_deref().unwrap()).collect();
        assert_eq!(got, ["2.0", "2.0", "2.0", "2.0", "1.0"]);
    }

    #[test]
    fn parses_package_downloads() {
        let p = parse(
            r#"<Project><ItemGroup>
<PackageDownload Include="A" Version="[1.0]" />
<PackageDownload Include="B" Version=" [2.0] ;[1.0]; " />
<PackageDownload Include="b" Version="[3.0];[1.0]" />
<PackageReference Include="B" Version="1.0" />
</ItemGroup></Project>"#,
        );
        let got: Vec<_> = p
            .iter()
            .map(|p| (p.kind, p.id.as_str(), p.version.as_deref().unwrap(), p.line))
            .collect();
        // NuGet downloads every listed version, so items that name the same
        // package are one entry.
        assert_eq!(
            got,
            [
                ("PackageDownload", "A", "[1.0]", 2),
                ("PackageDownload", "B", "[1.0];[2.0];[3.0]", 3),
                ("PackageReference", "B", "1.0", 5),
            ]
        );
    }

    #[test]
    fn rejects_malformed_xml() {
        assert!(parse_packages("<Project><ItemGroup></Project>").is_err());
    }

    // ---- diff ----

    #[test]
    fn diff_finds_added_and_changed_but_not_removed_or_same() {
        let old = parse(
            r#"<Project><ItemGroup>
<PackageReference Include="A" Version="1.0.0" />
<PackageReference Include="B" Version="1.0.0" />
<PackageReference Include="Gone" Version="1.0.0" />
</ItemGroup></Project>"#,
        );
        let new = parse(
            r#"<Project><ItemGroup>
<PackageReference Include="a" Version="1.0.0" />
<PackageReference Include="B" Version="2.0.0" />
<PackageReference Include="C" Version="1.0.0" />
</ItemGroup></Project>"#,
        );
        let changes = diff_packages(&old, new);
        assert_eq!(changes.len(), 2);
        assert!(matches!(&changes[0], Change::Changed { package, .. } if package.id == "B"));
        assert!(matches!(&changes[1], Change::Added(p) if p.id == "C"));
    }

    #[test]
    fn same_package_under_another_condition_is_a_new_item() {
        let old = parse(
            r#"<Project><ItemGroup><PackageReference Include="A" Version="1.0" /></ItemGroup></Project>"#,
        );
        let new = parse(
            r#"<Project><ItemGroup Condition="'$(X)'=='1'"><PackageReference Include="A" Version="1.0" /></ItemGroup></Project>"#,
        );
        assert_eq!(diff_packages(&old, new).len(), 1);
    }

    // ---- versions ----

    #[test]
    fn compares_versions() {
        use Ordering::*;
        assert_eq!(compare_versions("13.0.1", "13.0.3"), Some(Less));
        assert_eq!(compare_versions("13.0.3", "13.0.1"), Some(Greater));
        assert_eq!(compare_versions("10.0.0", "9.9.9"), Some(Greater));
        assert_eq!(compare_versions("1.0", "1.0.0"), Some(Equal));
        assert_eq!(compare_versions("1.2.3+abc", "1.2.3"), Some(Equal));
        assert_eq!(compare_versions("2.0.0-beta.1", "2.0.0"), Some(Less));
    }

    #[test]
    fn prerelease_labels_follow_semver() {
        // Each version is lower than the next one. The first eight are the
        // example from semver.org, section 11.
        let ascending = [
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-alpha.beta",
            "1.0.0-beta",
            "1.0.0-beta.2",
            "1.0.0-beta.11",
            "1.0.0-rc.1",
            "1.0.0",
            "2.0.0-beta.9",
            "2.0.0-beta.10",
            "2.0.0-beta.99999999999999999999",
            "2.0.0-beta.100000000000000000000",
        ];
        for (i, a) in ascending.iter().enumerate() {
            for (j, b) in ascending.iter().enumerate() {
                assert_eq!(compare_versions(a, b), Some(i.cmp(&j)), "{a} vs {b}");
            }
        }
        // Text is compared without regard to case, and has no numeric part.
        let equal = Some(Ordering::Equal);
        assert_eq!(compare_versions("1.0.0-RC.1", "1.0.0-rc.1"), equal);
        assert_eq!(compare_versions("1.0.0-rc.01", "1.0.0-rc.1"), equal);
        let greater = Some(Ordering::Greater);
        assert_eq!(compare_versions("1.0.0-beta9", "1.0.0-beta10"), greater);
    }

    #[test]
    fn compares_exact_ranges_and_version_lists() {
        use Ordering::*;
        assert_eq!(compare_versions("[2.0]", "[1.0]"), Some(Greater));
        assert_eq!(compare_versions("[1.0.0]", "1.0.0"), Some(Equal));
        // One version of a list was replaced: the order is clear.
        assert_eq!(
            compare_versions("[1.0];[3.0]", "[1.0];[2.0]"),
            Some(Greater)
        );
        assert_eq!(compare_versions("[2.0];[1.0]", "[1.0];[4.0]"), Some(Less));
        // Added, removed or several replaced: it is not.
        assert_eq!(compare_versions("[1.0]", "[1.0];[2.0]"), None);
        assert_eq!(compare_versions("[1.0];[2.0]", "[2.0]"), None);
        assert_eq!(compare_versions("[1.0];[2.0]", "[3.0];[4.0]"), None);
    }

    #[test]
    fn unresolvable_versions_do_not_compare() {
        assert_eq!(compare_versions("1.*", "1.0"), None);
        assert_eq!(compare_versions("$(DapperVersion)", "1.0"), None);
        assert_eq!(compare_versions("[1.0,2.0)", "1.0"), None);
        assert_eq!(compare_versions("1.2.3.4.5", "1.0"), None);
    }

    // ---- judging ----

    #[test]
    fn new_unknown_package_is_a_warning() {
        let r = judged(
            &checker(&[], &[]),
            added("Contoso.Widgets", Some("1.0.0")),
            &[],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].severity, Severity::Warning);
        assert!(r[0].message.contains("new package `Contoso.Widgets` 1.0.0"));
    }

    #[test]
    fn new_package_already_used_in_the_repo_is_info() {
        let r = judged(
            &checker(&[], &[]),
            added("Contoso.Widgets", Some("1.0.0")),
            &["contoso.widgets"],
        );
        assert_eq!(r[0].severity, Severity::Info);
        assert!(r[0].message.contains("already used elsewhere"));
    }

    #[test]
    fn allowed_package_is_info_and_skips_lookalike_check() {
        let r = judged(
            &checker(&["Newtonsoft.Jsonn"], &[]),
            added("newtonsoft.jsonn", Some("1.0")),
            &[],
        );
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].severity, Severity::Info);
        assert!(r[0].message.contains("approved"));
    }

    #[test]
    fn lookalike_of_a_popular_package_is_a_warning() {
        let r = judged(
            &checker(&[], &[]),
            added("Newtonsoft.Jsonn", Some("1.0.0")),
            &[],
        );
        assert_eq!(r[0].severity, Severity::Warning);
        assert!(r[0]
            .message
            .contains("looks like the popular package `Newtonsoft.Json`"));
    }

    #[test]
    fn popular_package_itself_is_only_new() {
        let r = judged(&checker(&[], &[]), added("Serilog", Some("3.1.1")), &[]);
        assert_eq!(r.len(), 1);
        assert!(r[0].message.starts_with("new package `Serilog`"));
    }

    #[test]
    fn non_ascii_id_is_an_error() {
        // Cyrillic small dze (U+0455) in place of the Latin "s".
        let id = "Newtonsoft.J\u{0455}on";
        let r = judged(&checker(&[], &[]), added(id, Some("1.0.0")), &[]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].severity, Severity::Error);
        assert!(r[0].message.contains("non-ASCII"));
        // The escaped form makes the odd character visible in the report.
        assert!(r[0].message.contains("\\u{455}"));
    }

    #[test]
    fn blocked_package_is_an_error_even_if_allowed_or_known() {
        let c = checker(&["Evil.Pkg"], &["evil.pkg"]);
        let r = judged(&c, added("Evil.Pkg", Some("1.0.0")), &["evil.pkg"]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].severity, Severity::Error);
        assert!(r[0].message.contains("blocked"));
        // Changing a blocked package is also reported.
        let r = judged(&c, changed("Evil.Pkg", "1.0.0", "1.0.1"), &[]);
        assert_eq!(r[0].severity, Severity::Error);
    }

    #[test]
    fn version_changes() {
        let c = checker(&[], &[]);
        let up = judged(&c, changed("Dapper", "2.0.0", "2.1.0"), &[]);
        assert_eq!(up.len(), 1);
        assert_eq!(up[0].severity, Severity::Info);
        assert!(up[0].message.contains("upgraded 2.0.0 -> 2.1.0"));

        let down = judged(&c, changed("Dapper", "2.1.0", "2.0.0"), &[]);
        assert_eq!(down[0].severity, Severity::Warning);
        assert!(down[0].message.contains("downgraded"));

        let pre = judged(&c, changed("Dapper", "2.0.0-beta.9", "2.0.0-beta.10"), &[]);
        assert_eq!(pre[0].code, "nuget.upgrade");
        let pre = judged(&c, changed("Dapper", "2.0.0-beta.10", "2.0.0-beta.9"), &[]);
        assert_eq!(pre[0].code, "nuget.downgrade");

        let prop = judged(&c, changed("Dapper", "2.1.0", "$(DapperVersion)"), &[]);
        assert_eq!(prop[0].severity, Severity::Info);
        assert!(prop[0].message.contains("changed"));
    }

    #[test]
    fn findings_carry_codes() {
        let c = checker(&[], &[]);
        let code = |change: Change| judged(&c, change, &[])[0].code;
        assert_eq!(
            code(added("Contoso.Widgets", Some("1.0"))),
            "nuget.new-package"
        );
        assert_eq!(
            code(added("Newtonsoft.Jsonn", Some("1.0"))),
            "nuget.lookalike-edit"
        );
        assert_eq!(
            code(added("Newtonsoft-Json", Some("1.0"))),
            "nuget.lookalike-separators"
        );
        assert_eq!(code(changed("Dapper", "2.1.0", "2.0.0")), "nuget.downgrade");
        assert_eq!(code(changed("Dapper", "2.0.0", "2.1.0")), "nuget.upgrade");
    }

    #[test]
    fn lookalike_subject_names_both_packages() {
        let r = judged(
            &checker(&[], &[]),
            added("Newtonsoft.Jsonn", Some("1.0")),
            &[],
        );
        assert_eq!(
            r[0].subject.as_deref(),
            Some("Newtonsoft.Jsonn ~ Newtonsoft.Json")
        );
        assert!(r[0].message.contains("one letter apart"));
    }

    #[test]
    fn watched_internal_packages_catch_imitations() {
        let c = NugetPackages::new(&Nuget {
            watch: vec!["Contoso.Internal.Pricing".to_string()],
            ..Default::default()
        });
        let r = judged(&c, added("Contoso.Internal.Pricinq", Some("9.9.9")), &[]);
        assert_eq!(r[0].severity, Severity::Warning);
        assert!(r[0].message.contains("`Contoso.Internal.Pricing`"));
        // The watched package itself is an ordinary new package.
        let own = judged(&c, added("Contoso.Internal.Pricing", Some("1.0.0")), &[]);
        assert_eq!(own[0].code, "nuget.new-package");
    }

    #[test]
    fn floating_version_is_a_warning() {
        let r = judged(
            &checker(&["Dapper"], &[]),
            added("Dapper", Some("2.*")),
            &[],
        );
        assert!(r.iter().any(|v| v.severity == Severity::Warning
            && v.code == "nuget.floating"
            && v.message.contains("floating version `2.*`")));
    }
}
