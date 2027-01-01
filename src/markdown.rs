//! `plumb check --format markdown`: a short summary for a pull request.
//!
//! File names, package names and the policy can contain anything, and whoever
//! wrote them should not be able to mention people, link to other issues or
//! hide findings. So nothing is passed on as markup: a word is either plain
//! letters and punctuation, or it is in a code span, where GitHub does not look
//! for any of this.

use crate::finding::{Finding, Severity};
use crate::policy;
use crate::report::{summarize, Meta};

/// Findings that are written out for each severity.
const MOST: usize = 20;
const MESSAGE: usize = 500;
const PATH: usize = 200;
/// GitHub does not accept a comment of more than 65,536 characters.
const TOTAL: usize = 60_000;

pub fn render(findings: &[Finding], meta: &Meta) -> String {
    let counts = summarize(findings);
    let mut out = format!("### plumb: {}\n", headline(&counts));
    let with = |severity: Severity| {
        let counted = findings.iter().filter(|f| f.waiver.is_none());
        counted
            .filter(|f| f.severity == severity)
            .collect::<Vec<_>>()
    };
    section(&mut out, "Errors", false, &with(Severity::Error));
    section(&mut out, "Warnings", false, &with(Severity::Warning));
    section(&mut out, "Info", true, &with(Severity::Info));
    let waived: Vec<&Finding> = findings.iter().filter(|f| f.waiver.is_some()).collect();
    section(&mut out, "Waived", true, &waived);

    let policy = match meta.policy_source {
        policy::FROM_BASE => "policy from the base branch",
        policy::FROM_WORKTREE => "policy from this change, because the base branch has none",
        policy::EXPLICIT => "policy named on the command line",
        _ => "no policy",
    };
    out.push_str(&format!(
        "\n<sub>plumb {}, compared with {} at {}, {policy}</sub>\n",
        env!("CARGO_PKG_VERSION"),
        code(&shorten(meta.base, PATH)),
        code(meta.merge_base.get(..12).unwrap_or(meta.merge_base)),
    ));
    out
}

fn headline(counts: &crate::report::Summary) -> String {
    let plural = |n: usize, one: &str| match n {
        1 => format!("1 {one}"),
        _ => format!("{n} {one}s"),
    };
    let parts: Vec<String> = [
        (counts.errors, plural(counts.errors, "error")),
        (counts.warnings, plural(counts.warnings, "warning")),
        (counts.info, format!("{} info", counts.info)),
        (counts.waived, format!("{} waived", counts.waived)),
    ]
    .into_iter()
    .filter(|(n, _)| *n > 0)
    .map(|(_, text)| text)
    .collect();
    if parts.is_empty() {
        "no findings".to_string()
    } else {
        parts.join(", ")
    }
}

fn section(out: &mut String, title: &str, folded: bool, findings: &[&Finding]) {
    if findings.is_empty() {
        return;
    }
    let count = findings.len();
    out.push_str(&if folded {
        format!("\n<details><summary>{title} ({count})</summary>\n\n")
    } else {
        format!("\n**{title}**\n\n")
    });
    let mut length = out.chars().count();
    let mut shown = 0;
    for finding in findings.iter().take(MOST) {
        let item = item(finding);
        length += item.chars().count();
        if length > TOTAL {
            break;
        }
        out.push_str(&item);
        shown += 1;
    }
    if shown < count {
        out.push_str(&format!(
            "- and {} more: run `plumb check` or see the JSON report\n",
            count - shown
        ));
    }
    if folded {
        out.push_str("\n</details>\n");
    }
}

fn item(f: &Finding) -> String {
    let mut place = shorten(&f.file, PATH);
    if let Some(line) = f.line {
        place.push_str(&format!(":{line}"));
    }
    let message = prose(&shorten(&f.message, MESSAGE));
    let mut out = format!(
        "- {}: {message} ({} {})",
        code(&place),
        code(f.code),
        code(&format!("#{}", &f.id[..8]))
    );
    if let Some(w) = &f.waiver {
        out.push_str(&format!(
            ". Waived by {} until {}: {}",
            prose(&shorten(&w.owner, PATH)),
            w.until,
            prose(&shorten(&w.reason, MESSAGE))
        ));
    }
    out.push('\n');
    out
}

/// Leaves out the middle of a text that is too long.
fn shorten(text: &str, most: usize) -> String {
    let count = text.chars().count();
    if count <= most {
        return text.to_string();
    }
    let half = (most - 1) / 2;
    let start = text.chars().take(half);
    start
        .chain(['…'])
        .chain(text.chars().skip(count - half))
        .collect()
}

/// One line without characters that change how the rest of it is shown.
fn visible(text: &str) -> String {
    let one = |c: char| match c {
        c if c.is_whitespace() || c.is_control() => ' ',
        // Marks that turn the direction of the text around, or take no space.
        '\u{61c}' | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' => '\u{fffd}',
        '\u{2060}'..='\u{2069}' | '\u{feff}' => '\u{fffd}',
        c => c,
    };
    text.chars().map(one).collect()
}

/// A code span. Its fence is longer than any run of backticks in the text.
fn code(text: &str) -> String {
    let text = visible(text);
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    // Spaces at the ends are needed next to a backtick and are not shown.
    let pad = if text.starts_with('`') || text.ends_with('`') || text.trim().is_empty() {
        " "
    } else {
        ""
    };
    format!("{fence}{pad}{text}{pad}{fence}")
}

/// A message. What is in backticks stays a code span; a name with a backtick
/// in it only moves the borders, and both kinds of text are safe.
fn prose(message: &str) -> String {
    let message = visible(message);
    let parts: Vec<&str> = message.split('`').collect();
    let last = parts.len() - 1;
    let mut out = String::new();
    for (i, part) in parts.iter().enumerate() {
        let in_code = i % 2 == 1;
        let piece = if in_code && i == last {
            format!("\\`{}", plain(part))
        } else if in_code && part.trim().is_empty() {
            "\\`\\`".to_string()
        } else if in_code {
            code(part)
        } else {
            plain(part)
        };
        // Two code spans in a row would become one.
        if out.ends_with('`') && piece.starts_with('`') {
            out.push(' ');
        }
        out.push_str(&piece);
    }
    out
}

fn plain(text: &str) -> String {
    let words = text.split(' ').map(|word| match word {
        "->" => "→".to_string(),
        word if is_plain(word) => word.to_string(),
        word => code(word),
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Whether GitHub shows a word as it is, without a mention, a link, an emoji
/// or any other markup.
fn is_plain(word: &str) -> bool {
    let ordinary = |c: char| c.is_alphanumeric() || ".,;:()'\"!?/%+=-–—…".contains(c);
    let lower = word.to_ascii_lowercase();
    word.chars().all(ordinary)
        && !lower.contains("://")
        && !lower.contains("www.")
        && !lower.contains("gh-")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::WaivedBy;

    const META: Meta = Meta {
        base: "origin/main",
        merge_base: "9f2c0123456789abcdef",
        head: "4be1",
        policy_source: "base",
        policy_sha256: None,
    };

    fn finding(severity: Severity, file: &str, message: &str) -> Finding {
        let (file, message) = (file.to_string(), message.to_string());
        Finding::new("rule", "rule.code", severity, file, Some(3), None, message)
    }

    #[test]
    fn nothing_found() {
        let text = render(&[], &META);
        assert_eq!(
            text,
            format!(
                "### plumb: no findings\n\n<sub>plumb {}, compared with `origin/main` at `9f2c01234567`, policy from the base branch</sub>\n",
                env!("CARGO_PKG_VERSION")
            )
        );
    }

    #[test]
    fn the_most_important_comes_first_and_the_rest_is_folded() {
        let mut waived = finding(Severity::Error, "d.cs", "accepted");
        waived.waiver = Some(Box::new(WaivedBy {
            owner: "Jane Doe".to_string(),
            reason: "see #12".to_string(),
            until: "2027-03-31".to_string(),
        }));
        let text = render(
            &[
                finding(Severity::Error, "a.cs", "broken"),
                finding(Severity::Error, "b.cs", "broken too"),
                finding(Severity::Warning, "b.cs", "odd"),
                finding(Severity::Info, "c.cs", "fine"),
                waived,
            ],
            &META,
        );
        assert!(text.starts_with("### plumb: 2 errors, 1 warning, 1 info, 1 waived\n"));
        let at = |part: &str| text.find(part).unwrap_or_else(|| panic!("{part}\n{text}"));
        let order = [
            at("**Errors**"),
            at("- `a.cs:3`: broken (`rule.code` `#"),
            at("**Warnings**"),
            at("<details><summary>Info (1)</summary>\n\n- `c.cs:3`: fine"),
            at("</details>"),
            at("<details><summary>Waived (1)</summary>\n\n- `d.cs:3`: accepted"),
            at(". Waived by Jane Doe until 2027-03-31: see `#12`\n\n</details>"),
            at("<sub>"),
        ];
        assert!(order.is_sorted(), "{order:?}\n{text}");
        assert_eq!(text.matches("d.cs").count(), 1, "{text}");
    }

    #[test]
    fn names_cannot_become_markup() {
        for (message, expected) in [
            (
                "new package `A.B` 1.0: check it",
                "new package `A.B` 1.0: check it",
            ),
            ("`A` 1.0 -> 2.0", "`A` 1.0 → 2.0"),
            ("approved in [nuget] allow", "approved in `[nuget]` allow"),
            ("(owner: @octocat)", "(owner: `@octocat)`"),
            (
                "see #1 and a/b#2 and GH-3",
                "see `#1` and `a/b#2` and `GH-3`",
            ),
            (
                "https://evil.test www.evil.test",
                "`https://evil.test` `www.evil.test`",
            ),
            (
                "<img src=x> **bold** _it_",
                "`<img` `src=x>` `**bold**` `_it_`",
            ),
            ("a\n\n# heading\r\n- item", "a  `#` heading  - item"),
            // A name with a backtick in it.
            ("file `a`@octocat`b` was", "file `a` `@octocat` `b` was"),
            ("left `open @octocat", "left \\`open `@octocat`"),
            ("nothing `` here", "nothing \\`\\` here"),
            ("turned \u{202e}around", "turned `\u{fffd}around`"),
        ] {
            assert_eq!(prose(message), expected, "{message:?}");
        }
    }

    #[test]
    fn code_spans_hold_any_name() {
        for (name, expected) in [
            ("a b.cs", "`a b.cs`"),
            ("a`b.cs", "``a`b.cs``"),
            ("`a``", "``` `a`` ```"),
            ("a\n@octocat", "`a @octocat`"),
            ("", "`  `"),
        ] {
            assert_eq!(code(name), expected, "{name:?}");
        }
    }

    #[test]
    fn long_lists_and_texts_are_cut() {
        let long = "@x ".repeat(5_000);
        let mut findings = Vec::new();
        for severity in [Severity::Error, Severity::Warning, Severity::Info] {
            findings.extend((0..30).map(|i| finding(severity, &format!("{i}{long}"), &long)));
        }
        // Together these would be longer than GitHub allows.
        let waiver = WaivedBy {
            owner: long.clone(),
            reason: long.clone(),
            until: "2027-03-31".to_string(),
        };
        for finding in &mut findings[20..30] {
            finding.waiver = Some(Box::new(waiver.clone()));
        }
        findings.extend_from_within(20..30);
        let text = render(&findings, &META);
        assert!(text.chars().count() < 65_000, "{}", text.chars().count());
        assert!(text.starts_with("### plumb: 20 errors, 30 warnings, 30 info, 20 waived\n"));
        assert!(text.contains("- and 10 more: "));
        assert_eq!(
            text.matches("<details>").count(),
            text.matches("</details>").count()
        );
        assert!(text.ends_with("</sub>\n"));

        assert_eq!(shorten("abcdefgh", 5), "ab…gh");
        assert_eq!(shorten("äöüß", 4), "äöüß");
    }
}
