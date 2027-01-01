//! Code that only some builds have, between `#if` and `#endif`.
//!
//! A test suite for several frameworks is full of it. plumb does not know what
//! is defined, so it reads all branches as if they were there together.

use std::ops::Range;

/// The branches from `#if` to its `#endif`.
#[derive(Debug, Default)]
struct Chain {
    /// Where each branch is in the text.
    branches: Vec<Range<usize>>,
    /// The line of the first `#else` or `#elif`.
    second: u32,
}

#[derive(Debug, Default)]
pub struct Branches(Vec<Chain>);

/// A branch that was not read.
#[derive(Debug, Clone)]
pub struct Unread {
    pub line: u32,
    /// With one space for any whitespace.
    pub text: String,
}

impl Branches {
    /// Empty if there are none, or if they do not fit together.
    pub fn find(text: &str) -> Self {
        let mut all: Vec<Chain> = Vec::new();
        // Which ones are open, and where their last branch starts.
        let mut open: Vec<(usize, usize)> = Vec::new();
        for (row, start, end, word) in directives(text) {
            if word == "if" {
                open.push((all.len(), end));
                all.push(Chain::default());
                continue;
            }
            let Some((chain, from)) = open.pop() else {
                return Branches::default();
            };
            let branches = &mut all[chain].branches;
            branches.push(from..start);
            if word != "endif" {
                if branches.len() == 1 {
                    all[chain].second = row;
                }
                open.push((chain, end));
            }
        }
        Branches(if open.is_empty() { all } else { Vec::new() })
    }

    /// Those with more than one branch.
    pub fn several(&self) -> Vec<usize> {
        let all = 0..self.0.len();
        all.filter(|i| self.0[*i].branches.len() > 1).collect()
    }

    /// The text without the directives. Of the chains in `single` it has only
    /// the first branch. There are spaces in place of what is missing, so that
    /// everything else stays where it is.
    pub fn join(&self, text: &str, single: &[usize]) -> String {
        let directives = directives(text).map(|(_, start, end, _)| start..end);
        let mut gaps: Vec<Range<usize>> = directives.collect();
        gaps.extend(single.iter().flat_map(|i| self.0[*i].others()));
        gaps.sort_by_key(|gap| gap.start);
        let mut joined = String::with_capacity(text.len());
        for gap in gaps {
            // One can be inside another.
            let start = gap.start.max(joined.len());
            if start >= gap.end {
                continue;
            }
            joined.push_str(&text[joined.len()..start]);
            for c in text[start..gap.end].chars() {
                let blank = if c == '\r' || c == '\n' { c } else { ' ' };
                joined.extend(std::iter::repeat_n(blank, c.len_utf8()));
            }
        }
        joined.push_str(&text[joined.len()..]);
        joined
    }

    /// What `join` leaves out.
    pub fn unread(&self, text: &str, single: &[usize]) -> Vec<Unread> {
        let all = single.iter().map(|i| &self.0[*i]);
        all.flat_map(|chain| {
            chain.others().map(|range| {
                let words: Vec<&str> = text[range].split_whitespace().collect();
                Unread {
                    line: chain.second,
                    text: words.join(" "),
                }
            })
        })
        .collect()
    }

    /// Whether some builds that have `of` do not have `part`. Both are
    /// positions in the text.
    pub fn divide(&self, part: usize, of: usize) -> bool {
        let mut all = self.0.iter().flat_map(|chain| &chain.branches);
        all.any(|branch| branch.contains(&part) && !branch.contains(&of))
    }
}

impl Chain {
    fn others(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.branches.iter().skip(1).cloned()
    }
}

/// The lines with `#if`, `#elif`, `#else` and `#endif`: number, start, end and
/// that word.
fn directives(text: &str) -> impl Iterator<Item = (u32, usize, usize, &str)> {
    let mut end = 0;
    let lines = text.split_inclusive('\n').zip(1..);
    lines.filter_map(move |(line, row)| {
        let start = end;
        end += line.len();
        let rest = line.trim_start().strip_prefix('#')?.trim_start();
        let word = rest.split(|c: char| !c.is_ascii_alphabetic()).next()?;
        let known = ["if", "elif", "else", "endif"].contains(&word);
        known.then_some((row, start, end, word))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "a\r\n  # if X // \u{e4}\u{1f600}\r\nb\r\n#elif Y\r\nc \u{e4}\r\n#else\r\nd\r\n#endif\r\n#region R\r\ne #if\r\n#endregion";

    #[test]
    fn everything_else_stays_where_it_is() {
        let branches = Branches::find(TEXT);
        for (single, left) in [
            (vec![], "a b c \u{e4} d #region R e #if #endregion"),
            (vec![0], "a b #region R e #if #endregion"),
        ] {
            let joined = branches.join(TEXT, &single);
            let words: Vec<&str> = joined.split_whitespace().collect();
            assert_eq!(words.join(" "), left);
            assert_eq!(joined.len(), TEXT.len());
            assert_eq!(joined.find("#region"), TEXT.find("#region"));
            assert_eq!(joined.lines().count(), TEXT.lines().count());
        }
        assert_eq!(branches.several(), [0]);
        assert!(branches.unread(TEXT, &[]).is_empty());
        let unread = branches.unread(TEXT, &[0]);
        let unread: Vec<(u32, &str)> = unread.iter().map(|u| (u.line, &*u.text)).collect();
        assert_eq!(unread, [(4, "c \u{e4}"), (4, "d")]);
    }

    #[test]
    fn knows_what_only_some_builds_have() {
        let branches = Branches::find(TEXT);
        let at = |c: char| TEXT.find(c).unwrap();
        for (part, of, divided) in [
            ('b', 'a', true),
            ('b', 'c', true),
            ('d', 'c', true),
            ('b', 'b', false),
            ('a', 'b', false),
        ] {
            assert_eq!(branches.divide(at(part), at(of)), divided, "{part} {of}");
        }
    }

    #[test]
    fn one_condition_can_be_inside_another_one() {
        let text = "#if A\na\n#else\n#if B\nb\n#else\nc\n#endif\nd\n#endif\n";
        let branches = Branches::find(text);
        assert_eq!(branches.several(), [0, 1]);
        let divide = |part, of| branches.divide(text.find(part).unwrap(), text.find(of).unwrap());
        assert!(divide("b\n", "a\n") && divide("b\n", "d\n"));
        assert!(!divide("d\n", "b\n"));
        for (single, left) in [
            (vec![], "a b c d"),
            (vec![1], "a b d"),
            (vec![0], "a"),
            (vec![1, 0], "a"),
        ] {
            let joined = branches.join(text, &single);
            let words: Vec<&str> = joined.split_whitespace().collect();
            assert_eq!(words.join(" "), left);
            assert_eq!(joined.len(), text.len());
        }
    }

    #[test]
    fn what_does_not_fit_together_is_left_alone() {
        for text in [
            "",
            "a",
            "#region A\n#endregion",
            "#if A",
            "#endif",
            "#else\n#endif",
            "#if A\n#endif\n#endif",
        ] {
            assert!(Branches::find(text).0.is_empty(), "{text:?}");
        }
    }
}
