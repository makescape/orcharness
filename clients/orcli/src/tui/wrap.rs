//! Text cut to the width of a column of the terminal, by display width.
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// Columns `text` takes in the terminal.
pub fn width(text: &str) -> usize {
    UnicodeWidthStr::width(text)
}

/// Characters that change the order in which the text around them is drawn.
fn reorders(ch: char) -> bool {
    matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Characters a terminal does not draw, which [`width`] counts.
fn undrawn(ch: char) -> bool {
    ch.is_control() && !matches!(ch, '\n' | '\t' | '\r')
}

pub(super) fn hidden(ch: char) -> bool {
    undrawn(ch) || reorders(ch)
}

/// `text` as it is drawn: without what would shift the columns after it, nor show its words in
/// another order.
pub fn drawn(text: &str) -> std::borrow::Cow<'_, str> {
    match text.contains(hidden) {
        true => text.replace(hidden, "").into(),
        false => text.into(),
    }
}

/// `text` the user is asked to allow: what they would not see in it is named.
pub fn revealed(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(hidden) {
        return text.into();
    }
    let mut shown = String::with_capacity(text.len() + 16);
    for ch in text.chars() {
        match hidden(ch) {
            true => shown.push_str(&format!("<U+{:04X}>", ch as u32)),
            false => shown.push(ch),
        }
    }
    shown.into()
}

/// `text` followed by spaces up to `width` columns.
pub fn pad(text: &str, to: usize) -> String {
    let mut padded = text.to_owned();
    padded.extend(std::iter::repeat_n(' ', to.saturating_sub(width(text))));
    padded
}

/// `text` cut to `to` columns, its end replaced by `…` when it does not fit.
pub fn truncate(text: &str, to: usize) -> String {
    if width(text) <= to {
        return text.to_owned();
    }
    let mut cut = String::new();
    let mut used = 0;
    for ch in text.chars() {
        let w = ch.width().unwrap_or(0);
        if used + w + 1 > to {
            break;
        }
        cut.push(ch);
        used += w;
    }
    cut.push('…');
    cut
}

/// The lines of `text` at most `width` columns wide: cut at a space when there is one,
/// in the middle of a word otherwise. A tab is four spaces. A line's indentation is kept,
/// and the lines it wraps into hang under it (when it takes less than half the width). The
/// spaces where a line is cut go: no line starts or ends with them, none is left empty.
/// A character wider than `width` alone still takes its line.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    wrap_hanging(text, width, true)
}

/// As [`wrap`], the wrapped lines starting at the left when `hang` is false: each line is
/// then only characters of `text`, for a caller that maps them back to it (styled prose).
pub fn wrap_hanging(text: &str, width: usize, hang: bool) -> Vec<String> {
    let width = width.max(1);
    let mut lines = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r').replace('\t', "    ");
        wrap_line(&raw, width, hang, &mut lines);
    }
    lines
}

fn wrap_line(raw: &str, width: usize, hanging: bool, lines: &mut Vec<String>) {
    let body = raw.trim_start_matches(' ');
    let lead = raw.len() - body.len();
    let hang = match hanging && lead * 2 < width {
        true => lead,
        false => 0,
    };
    let (mut line, mut used) = (" ".repeat(lead), lead);
    // Whether the line holds a character yet, past its indentation.
    let mut filled = false;
    let mut gap = "";
    let mut rest = body;
    while !rest.is_empty() {
        let end = rest.find(' ').unwrap_or(rest.len());
        let (word, after) = rest.split_at(end);
        let spaces = after.len() - after.trim_start_matches(' ').len();
        rest = &after[spaces..];
        let word_width = self::width(word);
        if filled && used + self::width(gap) + word_width <= width {
            line.push_str(gap);
            line.push_str(word);
            used += self::width(gap) + word_width;
        } else {
            if filled {
                lines.push(std::mem::take(&mut line));
                (line, used, filled) = (" ".repeat(hang), hang, false);
            }
            // At the start of a line: the word, cut in its middle when it is too long.
            for ch in word.chars() {
                let w = ch.width().unwrap_or(0);
                if used + w > width && (filled || used > hang) {
                    if filled {
                        lines.push(std::mem::take(&mut line));
                    }
                    (line, used) = (" ".repeat(hang), hang);
                }
                line.push(ch);
                (used, filled) = (used + w, true);
            }
        }
        gap = &after[..spaces];
    }
    lines.push(line);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Escapes and direction marks neither move the columns nor turn the words around; what the
    /// user is asked to allow names them.
    #[test]
    fn what_is_not_drawn_is_not_counted_and_never_hidden_in_a_request() {
        let trap = "\u{1b}[31mrm\u{0} \u{202e}txt.cod\u{202c}\n\tend";
        assert_eq!(drawn(trap), "[31mrm txt.cod\n\tend");
        assert_eq!(
            revealed(trap),
            "<U+001B>[31mrm<U+0000> <U+202E>txt.cod<U+202C>\n\tend"
        );
        for plain in ["é漢字🙂 mot", "a\r\nb"] {
            assert_eq!(
                (drawn(plain), revealed(plain)),
                (plain.into(), plain.into())
            );
        }
    }

    #[test]
    fn a_line_is_cut_at_a_space_and_a_long_word_in_its_middle() {
        assert_eq!(wrap("un deux trois", 8), ["un deux", "trois"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("a\n\nb", 10), ["a", "", "b"]);
    }

    /// The spaces where a line is cut go with the cut: no empty line, none ending with
    /// spaces; an indented line wraps under its indentation; a deep one starts at the left.
    #[test]
    fn a_cut_leaves_no_empty_line_and_keeps_the_indentation() {
        assert_eq!(wrap("ab  cd", 2), ["ab", "cd"]);
        assert_eq!(wrap("un    deux", 4), ["un", "deux"]);
        assert_eq!(
            wrap("    un deux trois quatre", 12),
            ["    un deux", "    trois", "    quatre"]
        );
        assert_eq!(wrap("          long", 8), ["long"]);
        assert_eq!(wrap("x 日日日", 3), ["x", "日", "日", "日"]);
        for (text, columns) in [
            ("ab 日本語です", 5),
            ("  - item long long", 6),
            ("a\tb c", 3),
        ] {
            assert!(wrap(text, columns)
                .iter()
                .all(|line| width(line) <= columns));
        }
    }

    #[test]
    fn indentation_and_wide_characters_count_their_columns() {
        assert_eq!(wrap("    x = 1", 20), ["    x = 1"]);
        assert_eq!(wrap("日本語日本語", 6), ["日本語", "日本語"]);
        assert!(wrap("é".repeat(30).as_str(), 7)
            .iter()
            .all(|line| width(line) <= 7));
    }

    #[test]
    fn padding_and_truncation_follow_the_display_width() {
        assert_eq!(pad("ab", 4), "ab  ");
        assert_eq!(pad("abcdef", 4), "abcdef");
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
    }
}
