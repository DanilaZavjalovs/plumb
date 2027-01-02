//! Waivers: findings that a named person has accepted for a limited time.
//!
//! A waived finding stays in every report, but does not fail the run. Waivers
//! come from the policy of the base branch, so a change cannot waive its own
//! findings; the rule `policy-change` shows the ones that it adds.

use crate::finding::{Finding, WaivedBy};
use crate::policy::{self, LoadedPolicy};
use crate::{record, rules, stats};
use anyhow::{bail, Context, Result};
use globset::GlobMatcher;
use serde::Deserialize;
use std::collections::BTreeSet;
use toml::value::{Date, Datetime};
use toml::Spanned;

/// As many characters of an id as `plumb check` prints.
const MIN_ID: usize = 8;
const FULL_ID: usize = 12;

/// Covers findings either by `id`, or by `rule` and `path`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Waiver {
    /// A rule, or one `code` of a rule.
    #[serde(default)]
    pub rule: Option<String>,
    /// Glob, matched like the one of `[[protected]]`.
    #[serde(default)]
    pub path: Option<String>,
    /// Id of a finding, or its first characters.
    #[serde(default)]
    pub id: Option<String>,
    pub reason: String,
    pub owner: String,
    /// The last day on which the waiver counts, in UTC.
    pub until: Datetime,
}

/// What a waiver covers. Two waivers with the same target are one too many.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target<'a> {
    Id(String),
    Rule { rule: &'a str, path: &'a str },
}

impl Waiver {
    pub fn target(&self) -> Result<Target<'_>> {
        match (&self.id, &self.rule, &self.path) {
            (Some(id), None, None) => {
                let short = id.trim_start_matches('#').to_ascii_lowercase();
                let hex = short.chars().all(|c| c.is_ascii_hexdigit());
                if !hex || !(MIN_ID..=FULL_ID).contains(&short.len()) {
                    bail!("`id` must be {MIN_ID} to {FULL_ID} characters of a finding id, as `plumb check` prints it");
                }
                Ok(Target::Id(short))
            }
            (None, Some(rule), Some(path)) => Ok(Target::Rule { rule, path }),
            _ => bail!("it needs either `id`, or both `rule` and `path`"),
        }
    }

    fn last_day(&self) -> Result<Date> {
        match (self.until.date, self.until.time) {
            (Some(date), None) => Ok(date),
            _ => bail!("`until` must be a date without a time, such as 2027-03-31"),
        }
    }

    fn validate(&self) -> Result<()> {
        if let Target::Rule { rule, path } = self.target()? {
            if !rules::is_known(rule) {
                bail!("unknown rule `{rule}`: use the `rule` or the `code` of a finding");
            }
            policy::glob(path)?;
        }
        for (key, value) in [("reason", &self.reason), ("owner", &self.owner)] {
            if value.trim().is_empty() {
                bail!("`{key}` is empty");
            }
        }
        self.last_day().map(|_| ())
    }
}

/// Checks what the types cannot express. `text` is the whole policy.
pub fn validate(waivers: &[Spanned<Waiver>], text: &str) -> Result<()> {
    let mut targets = BTreeSet::new();
    for entry in waivers {
        let waiver = entry.get_ref();
        let place = || {
            format!(
                "waiver in line {}",
                policy::line_at(text, entry.span().start)
            )
        };
        waiver.validate().with_context(place)?;
        if !targets.insert(waiver.target()?) {
            bail!("{}: another one is for the same findings", place());
        }
    }
    Ok(())
}

/// The current day in UTC.
pub fn today() -> Result<Date> {
    let now = record::now_unix();
    let day: Datetime = stats::format_date(now).parse()?;
    // Without a clock no waiver would ever end.
    day.date.filter(|_| now > 0).context(
        "the clock of this computer is not set, so plumb cannot tell which waivers have ended",
    )
}

struct Entry<'a> {
    target: Target<'a>,
    glob: Option<GlobMatcher>,
    until: Date,
    waiver: &'a Waiver,
}

impl<'a> Entry<'a> {
    fn new(waiver: &'a Waiver) -> Result<Self> {
        let target = waiver.target()?;
        let glob = match target {
            Target::Rule { path, .. } => Some(policy::glob(path)?),
            Target::Id(_) => None,
        };
        Ok(Self {
            target,
            glob,
            until: waiver.last_day()?,
            waiver,
        })
    }

    fn covers(&self, finding: &Finding) -> bool {
        match &self.target {
            Target::Id(id) => finding.id.starts_with(id),
            Target::Rule { rule, .. } => {
                let path = finding.file.as_str();
                (finding.rule == *rule || finding.code == *rule)
                    // A folder ends with `/`; its glob may leave that out.
                    && self.glob.as_ref().is_some_and(|glob| {
                        glob.is_match(path) || glob.is_match(path.trim_end_matches('/'))
                    })
            }
        }
    }
}

/// Marks the findings that a waiver covers and moves them to the end.
pub fn apply(findings: &mut [Finding], loaded: &LoadedPolicy, today: Date) -> Result<()> {
    // The change brought this policy along, with its waivers.
    if loaded.source == policy::FROM_WORKTREE {
        return Ok(());
    }
    let waivers = loaded.policy.waiver.iter().map(Spanned::get_ref);
    let entries = waivers.map(Entry::new).collect::<Result<Vec<_>>>()?;
    for finding in findings.iter_mut() {
        // Whoever could waive these could switch off everything else.
        if policy::is_policy_file(&finding.file) {
            continue;
        }
        let covering = || entries.iter().filter(|e| e.covers(finding));
        if let Some(entry) = covering().find(|e| today <= e.until) {
            finding.waiver = Some(Box::new(WaivedBy {
                owner: one_line(&entry.waiver.owner),
                reason: one_line(&entry.waiver.reason),
                until: entry.until.to_string(),
            }));
        } else if let Some(entry) = covering().max_by_key(|e| e.until) {
            let owner = one_line(&entry.waiver.owner);
            let note = format!(" (the waiver by {owner} ended on {})", entry.until);
            finding.message.push_str(&note);
        }
    }
    findings.sort_by_key(|f| f.waiver.is_some());
    Ok(())
}

/// Text from the policy on one line, so that it cannot look like more output.
pub fn one_line(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::Severity;

    fn loaded(entries: &[(&str, &str)]) -> LoadedPolicy {
        let text: String = entries
            .iter()
            .map(|(what, until)| {
                format!(
                    "[[waiver]]\n{what}\nreason = \"r\"\nowner = \"{until}\"\nuntil = {until}\n"
                )
            })
            .collect();
        LoadedPolicy::parse(&text, "base").unwrap()
    }

    fn finding(file: &str) -> Finding {
        let (rule, code) = ("risky-file", "risky-file.ignored");
        let message = "m".to_string();
        Finding::new(rule, code, Severity::Info, file.into(), None, None, message)
    }

    fn day(text: &str) -> Date {
        text.parse::<Datetime>().unwrap().date.unwrap()
    }

    /// `until` of the waiver that covers the file, and the message.
    fn judge(policy: &LoadedPolicy, file: &str, today: &str) -> (Option<String>, String) {
        let mut findings = [finding(file)];
        apply(&mut findings, policy, day(today)).unwrap();
        let [finding] = findings;
        (finding.waiver.map(|w| w.until), finding.message)
    }

    #[test]
    fn a_waiver_counts_to_the_end_of_its_last_day() {
        let policy = loaded(&[("rule = \"risky-file\"\npath = \"a\"", "2027-03-31")]);
        for today in ["2026-12-31", "2027-03-30", "2027-03-31"] {
            let (until, message) = judge(&policy, "a", today);
            assert_eq!(until.as_deref(), Some("2027-03-31"), "{today}");
            assert_eq!(message, "m");
        }
        for today in ["2027-04-01", "2028-01-01"] {
            let (until, message) = judge(&policy, "a", today);
            assert_eq!(until, None, "{today}");
            assert_eq!(message, "m (the waiver by 2027-03-31 ended on 2027-03-31)");
        }
    }

    #[test]
    fn one_that_counts_wins_over_one_that_ended() {
        let policy = loaded(&[
            ("rule = \"risky-file\"\npath = \"a\"", "2027-01-31"),
            ("rule = \"risky-file\"\npath = \"*\"", "2027-02-28"),
            ("rule = \"risky-file.ignored\"\npath = \"*\"", "2027-03-31"),
        ]);
        let until = |today: &str| judge(&policy, "a", today).0;
        assert_eq!(until("2027-01-01").as_deref(), Some("2027-01-31"));
        assert_eq!(until("2027-02-01").as_deref(), Some("2027-02-28"));
        assert_eq!(until("2027-03-01").as_deref(), Some("2027-03-31"));
        let (_, message) = judge(&policy, "a", "2027-05-01");
        assert!(message.ends_with("ended on 2027-03-31)"), "{message}");
    }

    #[test]
    fn paths_of_folders_match_with_and_without_the_slash() {
        for path in [
            "libs/sub",
            "libs/sub/",
            "libs/sub/**",
            "libs/**",
            "LIBS/Sub",
        ] {
            let what = format!("rule = \"risky-file\"\npath = \"{path}\"");
            let policy = loaded(&[(what.as_str(), "2027-03-31")]);
            let got = judge(&policy, "libs/sub/", "2027-01-01").0;
            assert!(got.is_some(), "{path}");
        }
        for path in [".", "./", "**"] {
            let what = format!("rule = \"risky-file\"\npath = \"{path}\"");
            let policy = loaded(&[(what.as_str(), "2027-03-31")]);
            assert!(judge(&policy, "./", "2027-01-01").0.is_some(), "{path}");
        }
    }

    #[test]
    fn text_from_the_policy_stays_on_one_line() {
        assert_eq!(one_line(" a\n\tb \u{1b}[2J c\r\n"), "a b [2J c");
    }
}
