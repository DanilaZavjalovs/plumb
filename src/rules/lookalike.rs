//! Offline look-alike detection for package IDs.
//!
//! A package ID is reported when it is *not* on the bundled list of popular
//! packages but is suspiciously close to one that is. Closeness means:
//!
//! 1. equal after dropping `.`, `-`, `_` and case (`Newtonsoft-Json`), or
//! 2. equal after also folding common confusables (`0`/`o`, `1`/`l`, `rn`/`m`,
//!    `vv`/`w`), or
//! 3. one edit apart (insertion, deletion, substitution or swap of two
//!    neighbouring letters), for names of at least [`MIN_FUZZY_LEN`] letters.
//!
//! This is a heuristic and can be wrong in both directions. Names in the same
//! family that differ by one letter (for example `AWSSDK.SES` and
//! `AWSSDK.SQS`) are the main source of false positives; the policy's
//! `[nuget] allow` list silences them.

const POPULAR_RAW: &str = include_str!("../../data/popular-nuget.txt");

/// Shorter names are only matched exactly (after normalisation): with a few
/// letters, one edit apart says nothing.
const MIN_FUZZY_LEN: usize = 6;

struct Popular {
    raw: String,
    lower: String,
    skeleton: String,
    chars: Vec<char>,
    normalized: String,
}

impl Popular {
    fn new(raw: &str) -> Self {
        let normalized = normalize(raw);
        Popular {
            raw: raw.to_string(),
            lower: raw.to_lowercase(),
            skeleton: skeleton(raw),
            chars: normalized.chars().collect(),
            normalized,
        }
    }
}

/// Why an ID was matched to a popular package. Each reason has its own
/// finding code, so `plumb stats` can show which heuristic is noisy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    /// Equal after dropping `.`, `-`, `_` and case.
    Separators,
    /// Equal after folding confusable characters (`0`/`o`, `rn`/`m`...).
    Confusable,
    /// One edit apart (insertion, deletion, substitution, neighbour swap).
    OneEdit,
}

impl How {
    pub fn code(self) -> &'static str {
        match self {
            How::Separators => "nuget.lookalike-separators",
            How::Confusable => "nuget.lookalike-confusable",
            How::OneEdit => "nuget.lookalike-edit",
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            How::Separators => "the same name apart from separators or case",
            How::Confusable => "the same name apart from look-alike characters",
            How::OneEdit => "one letter apart",
        }
    }
}

pub struct Match<'a> {
    pub popular: &'a str,
    pub how: How,
}

pub struct Lookalikes {
    popular: Vec<Popular>,
}

impl Lookalikes {
    /// The list bundled into the binary (`data/popular-nuget.txt`).
    pub fn bundled() -> Self {
        Self::from_text(POPULAR_RAW)
    }

    /// One ID per line; blank lines and lines starting with `#` are ignored.
    pub fn from_text(text: &str) -> Self {
        let popular: Vec<Popular> = text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(Popular::new)
            .collect();
        Self { popular }
    }

    /// Adds IDs from the policy (`[nuget] watch`), for example internal packages.
    pub fn with_extra(mut self, ids: &[String]) -> Self {
        for id in ids {
            let id = id.trim();
            if !id.is_empty() {
                self.popular.push(Popular::new(id));
            }
        }
        self
    }

    /// The popular package that `id` imitates and why, or `None` if `id` is
    /// itself on the list or does not resemble any entry.
    pub fn find_match(&self, id: &str) -> Option<Match<'_>> {
        let lower = id.to_lowercase();
        if self.popular.iter().any(|p| p.lower == lower) {
            return None;
        }
        let norm = normalize(id);
        let skel = skeleton(id);
        let chars: Vec<char> = norm.chars().collect();

        for p in &self.popular {
            let how = if p.normalized == norm {
                Some(How::Separators)
            } else if p.skeleton == skel {
                Some(How::Confusable)
            } else {
                let close_in_length = chars.len().abs_diff(p.chars.len()) <= 1;
                let long_enough = chars.len() >= MIN_FUZZY_LEN && p.chars.len() >= MIN_FUZZY_LEN;
                if close_in_length && long_enough && edit_distance(&chars, &p.chars) <= 1 {
                    Some(How::OneEdit)
                } else {
                    None
                }
            };
            if let Some(how) = how {
                return Some(Match {
                    popular: p.raw.as_str(),
                    how,
                });
            }
        }
        None
    }

    #[cfg(test)]
    pub fn find(&self, id: &str) -> Option<&str> {
        self.find_match(id).map(|m| m.popular)
    }
}

/// Lower-case and drop the separators NuGet IDs use interchangeably.
fn normalize(id: &str) -> String {
    id.chars()
        .filter(|c| !matches!(*c, '.' | '-' | '_'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// `normalize` plus folding of common visual confusables.
fn skeleton(id: &str) -> String {
    normalize(id)
        .replace("rn", "m")
        .replace("vv", "w")
        .replace('0', "o")
        .replace('1', "l")
}

/// Optimal string alignment distance: Levenshtein plus swapping two
/// neighbouring characters as a single edit.
fn edit_distance(a: &[char], b: &[char]) -> usize {
    let (n, m) = (a.len(), b.len());
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[0].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut v = (d[i - 1][j] + 1)
                .min(d[i][j - 1] + 1)
                .min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                v = v.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = v;
        }
    }
    d[n][m]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bundled() -> Lookalikes {
        Lookalikes::bundled()
    }

    #[test]
    fn flags_typos_and_separator_swaps() {
        let l = bundled();
        assert_eq!(l.find("Newtonsoft.Jsonn"), Some("Newtonsoft.Json"));
        assert_eq!(l.find("Newtonsoft-Json"), Some("Newtonsoft.Json"));
        assert_eq!(l.find("Serilog.Sinks.Fle"), Some("Serilog.Sinks.File"));
        assert_eq!(l.find("FluentAssertion"), Some("FluentAssertions"));
    }

    #[test]
    fn flags_neighbouring_letter_swap() {
        assert_eq!(bundled().find("Newtonsfot.Json"), Some("Newtonsoft.Json"));
    }

    #[test]
    fn flags_confusable_characters() {
        let l = bundled();
        assert_eq!(
            l.find("Micr0soft.Extensions.Logging"),
            Some("Microsoft.Extensions.Logging")
        );
        // Short names are matched through the confusable fold, not edit distance.
        assert_eq!(l.find("M0q"), Some("Moq"));
    }

    #[test]
    fn ignores_listed_and_unrelated_names() {
        let l = bundled();
        for id in [
            "Newtonsoft.Json",
            "newtonsoft.json",
            "Contoso.Pricing.Engine",
            "Serilog.Sinks.Elasticsearch",
            "Dapper.Contrib",
            "Humanizer.Core",
            "Polly",
            "xunit",
            "StripeApi.Net",
        ] {
            assert_eq!(l.find(id), None, "{id} should not be flagged");
        }
    }

    #[test]
    fn reports_why_it_matched() {
        let l = bundled();
        let how = |id: &str| l.find_match(id).map(|m| m.how);
        assert_eq!(how("Newtonsoft-Json"), Some(How::Separators));
        assert_eq!(how("Micr0soft.Extensions.Logging"), Some(How::Confusable));
        assert_eq!(how("Newtonsoft.Jsonn"), Some(How::OneEdit));
        assert_eq!(how("Newtonsoft.Json"), None);
        assert_eq!(How::OneEdit.code(), "nuget.lookalike-edit");
    }

    #[test]
    fn extra_ids_from_the_policy_are_matched_and_exempt() {
        let l = Lookalikes::bundled().with_extra(&[
            "Contoso.Internal.Pricing".to_string(),
            "  ".to_string(),
        ]);
        // The internal package itself is fine; an imitation is not.
        assert_eq!(l.find("Contoso.Internal.Pricing"), None);
        assert_eq!(
            l.find("Contoso.Internal.Pricinq"),
            Some("Contoso.Internal.Pricing")
        );
        assert_eq!(l.find("Contoso.Internal.Claims"), None);
    }

    #[test]
    fn short_names_are_not_fuzzy_matched() {
        // `Mog` is one substitution from `Moq`, but 3 letters prove nothing.
        assert_eq!(bundled().find("Mog"), None);
    }

    #[test]
    fn uses_a_custom_list() {
        let l = Lookalikes::from_text("# comment\n\nContoso.Pricing\r\n");
        assert_eq!(l.find("Contoso.Pricng"), Some("Contoso.Pricing"));
        assert_eq!(l.find("Newtonsoft.Jsonn"), None);
    }

    #[test]
    fn edit_distance_basics() {
        let d = |a: &str, b: &str| {
            let a: Vec<char> = a.chars().collect();
            let b: Vec<char> = b.chars().collect();
            edit_distance(&a, &b)
        };
        assert_eq!(d("kitten", "kitten"), 0);
        assert_eq!(d("kitten", "sitten"), 1);
        assert_eq!(d("kitten", "kittn"), 1);
        assert_eq!(d("ab", "ba"), 1);
        assert_eq!(d("abc", "xyz"), 3);
        assert_eq!(d("", "abc"), 3);
    }

    #[test]
    fn bundled_list_is_clean() {
        let mut seen = std::collections::HashSet::new();
        for line in POPULAR_RAW.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            assert!(line.is_ascii(), "non-ASCII entry: {line}");
            assert!(seen.insert(line.to_lowercase()), "duplicate entry: {line}");
        }
        assert!(seen.len() > 100, "list looks truncated");
    }
}
