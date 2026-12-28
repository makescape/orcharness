//! The regex of a request, and the matching lines of one file with their
//! context. Pure: no file system.
use crate::reply::{cap_line, Line};
use crate::request::{GrepRequest, RequestError};
use regex::bytes::{Regex, RegexBuilder};

/// Compiled programs stay small whatever the pattern.
const REGEX_SIZE_LIMIT: usize = 8 * 1024 * 1024;

/// Compiled line matcher and the pattern properties used by the index planner.
pub struct Matcher {
    /// Bounded byte regex used for exact matching after file selection.
    pub regex: Regex,
    /// The pattern actually compiled (literal escaped, word bounds added).
    pub pattern: String,
    /// Whether the matcher ignores case for this search.
    pub ignore_case: bool,
}

impl Matcher {
    /// Builds the regex using the request's literal, word-boundary and case options.
    pub fn new(request: &GrepRequest) -> Result<Self, RequestError> {
        let mut pattern = if request.literal {
            regex::escape(&request.pattern)
        } else {
            request.pattern.clone()
        };
        if request.whole_word {
            pattern = format!(r"\b(?:{pattern})\b");
        }
        let regex = RegexBuilder::new(&pattern)
            // The whole-file fast path must see the same line anchors as
            // the individual lines below, including a CRLF terminator.
            .multi_line(true)
            .crlf(true)
            .case_insensitive(request.ignore_case)
            .size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|e| RequestError(format!("invalid regex: {e}")))?;
        Ok(Self {
            regex,
            pattern,
            ignore_case: request.ignore_case,
        })
    }

    /// Matching lines of `text` (at most `budget`), with `before`/`after`
    /// lines of context, windows merged. `None` when nothing matches.
    pub fn lines(
        &self,
        text: &[u8],
        before: usize,
        after: usize,
        budget: usize,
    ) -> Option<(Vec<Line>, usize)> {
        // An empty file has no line, even for a pattern that matches "".
        if budget == 0 || text.is_empty() || !self.regex.is_match(text) {
            return None;
        }
        let lines: Vec<&[u8]> = text.split(|b| *b == b'\n').collect();
        // A final newline does not start an extra line.
        let count = if text.ends_with(b"\n") {
            lines.len() - 1
        } else {
            lines.len()
        };
        let matched: Vec<usize> = (0..count)
            .filter(|&i| self.regex.is_match(lines[i]))
            .take(budget)
            .collect();
        if matched.is_empty() {
            // The match spans lines (`\n` in the pattern): report its first line.
            let span = self.regex.find(text)?;
            // A zero-width match after a final newline has no line to report.
            if !span.as_bytes().contains(&b'\n') {
                return None;
            }
            let at = span.start();
            let line = text[..at].iter().filter(|b| **b == b'\n').count();
            return Some((
                vec![Line {
                    number: line as u64 + 1,
                    text: cap_line(lines[line]),
                    matched: true,
                }],
                1,
            ));
        }
        let mut out: Vec<Line> = Vec::new();
        let mut next = 0;
        for &m in &matched {
            let from = m.saturating_sub(before).max(next);
            let to = (m + after).min(count.saturating_sub(1)).max(m);
            // `from` starts after the lines already pushed: windows merge.
            for (i, line) in lines.iter().enumerate().take(to + 1).skip(from) {
                out.push(Line {
                    number: i as u64 + 1,
                    text: cap_line(line),
                    matched: i == m || matched.binary_search(&i).is_ok(),
                });
            }
            next = next.max(to + 1);
        }
        Some((out, matched.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matcher(f: impl FnOnce(&mut GrepRequest)) -> Matcher {
        let mut request = GrepRequest::new("x");
        f(&mut request);
        Matcher::new(&request).unwrap()
    }

    fn numbers(lines: &[Line]) -> Vec<(u64, bool)> {
        lines.iter().map(|l| (l.number, l.matched)).collect()
    }

    #[test]
    fn literal_case_and_word_options() {
        let m = matcher(|r| {
            r.pattern = "a.b".into();
            r.literal = true;
        });
        assert!(m.regex.is_match(b"x a.b y") && !m.regex.is_match(b"axb"));
        let m = matcher(|r| {
            r.pattern = "Fn".into();
            r.ignore_case = true;
            r.whole_word = true;
        });
        assert!(m.regex.is_match(b"pub fn x") && !m.regex.is_match(b"pub fnx"));
        assert!(Matcher::new(&GrepRequest::new("(")).is_err());
    }

    #[test]
    fn an_empty_pattern_gives_every_line_and_nothing_for_an_empty_file() {
        let m = matcher(|r| r.pattern = String::new());
        let (lines, n) = m.lines(b"a\n\nb\n", 0, 0, 10).unwrap();
        assert_eq!(
            (n, numbers(&lines)),
            (3, vec![(1, true), (2, true), (3, true)])
        );
        assert!(m.lines(b"", 0, 0, 10).is_none());
    }

    #[test]
    fn context_windows_merge_and_the_budget_stops_early() {
        let text = b"a\nx1\nb\nc\nx2\nd\ne\nf\nx3\n";
        let m = matcher(|_| {});
        let (lines, n) = m.lines(text, 1, 1, 10).unwrap();
        assert_eq!(n, 3);
        assert_eq!(
            numbers(&lines),
            [
                (1, false),
                (2, true),
                (3, false),
                (4, false),
                (5, true),
                (6, false),
                (8, false),
                (9, true)
            ]
        );
        let (lines, n) = m.lines(text, 0, 0, 2).unwrap();
        assert_eq!((n, numbers(&lines)), (2, vec![(2, true), (5, true)]));
        assert!(m.lines(b"rien\n", 0, 0, 10).is_none());
        assert!(m.lines(text, 0, 0, 0).is_none());
    }

    #[test]
    fn line_anchors_find_a_complete_line_in_the_middle_or_at_eof() {
        let m = matcher(|r| r.pattern = "^CHANVRE$".into());
        for text in [
            b"LIN\nCHANVRE\n".as_slice(),
            b"LIN\nCHANVRE",
            b"LIN\r\nCHANVRE\r\nCHANVRE CLAIR\r\n",
        ] {
            let (lines, n) = m.lines(text, 1, 0, 3).unwrap();
            assert_eq!((n, numbers(&lines)), (1, vec![(1, false), (2, true)]));
            assert_eq!(lines[1].text, "CHANVRE");
        }
        assert!(m.lines(b"LIN\nXCHANVRE\nCHANVRE X\n", 0, 0, 3).is_none());
    }

    #[test]
    fn a_final_newline_does_not_create_a_matching_empty_line() {
        for pattern in ["^$", "(?m)^$"] {
            let m = matcher(|r| r.pattern = pattern.into());
            assert!(m.lines(b"LIN\n", 0, 0, 10).is_none());
            let (lines, n) = m.lines(b"LIN\n\nCHANVRE\n", 0, 0, 10).unwrap();
            assert_eq!((n, numbers(&lines)), (1, vec![(2, true)]));
        }
    }

    #[test]
    fn a_match_across_lines_reports_its_first_line() {
        let m = matcher(|r| r.pattern = r"a\nb".into());
        let (lines, n) = m.lines(b"z\na\nb\n", 0, 0, 10).unwrap();
        assert_eq!((n, numbers(&lines)), (1, vec![(2, true)]));
    }
}
