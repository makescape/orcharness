//! What the user typed after `/skill:name`, put where the text of an extension asks for it, as
//! Claude Code does (`$ARGUMENTS`). Shared by the Kernel and Bash, which give the same text for
//! the same message.

/// `body` with every `$ARGUMENTS` replaced by `args`, and whether there was one. `\$ARGUMENTS` is
/// the word itself, `$ARGUMENTS_X` and `$ARGUMENTS[0]` are other words. What the user typed is
/// never read for another one.
///
/// It ends at `limit` bytes, and nothing past them is ever made: a short text may ask for a long
/// message thousands of times. The blank it would start with does not count, and is left out.
pub fn fill(body: &str, args: &str, limit: usize) -> (String, bool) {
    const WORD: &str = "$ARGUMENTS";
    let mut out = String::with_capacity((body.len() + args.len()).min(limit));
    let (mut rest, mut filled) = (body, false);
    while let Some(at) = rest.find(WORD) {
        let after = &rest[at + WORD.len()..];
        let other =
            after.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '['));
        let whole = match rest[..at].strip_suffix('\\') {
            _ if other => put(&mut out, &rest[..at + WORD.len()], limit),
            Some(before) => put(&mut out, before, limit) && put(&mut out, WORD, limit),
            None => {
                put(&mut out, &rest[..at], limit) && {
                    filled |= out.len() < limit;
                    put(&mut out, args, limit)
                }
            }
        };
        if !whole {
            return (out, filled);
        }
        rest = after;
    }
    put(&mut out, rest, limit);
    (out, filled)
}

/// Adds `text` to `out`, which stays within `limit`: whether all of it went in.
fn put(out: &mut String, text: &str, limit: usize) -> bool {
    let text = match out.is_empty() {
        true => text.trim_start(),
        false => text,
    };
    let mut end = text.len().min(limit - out.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&text[..end]);
    end == text.len()
}

#[cfg(test)]
mod tests {
    use super::fill;

    #[test]
    fn arguments_go_where_the_text_asks_for_them() {
        let filled = |body: &str| fill(body, "a $ARGUMENTS b", usize::MAX);
        assert_eq!(
            filled("Fix $ARGUMENTS, then $ARGUMENTS."),
            ("Fix a $ARGUMENTS b, then a $ARGUMENTS b.".into(), true)
        );
        for body in ["Fix it.", "$ARGUMENTS_X", "$ARGUMENTS[0]", "$ARGUMENT"] {
            assert_eq!(filled(body), (body.into(), false), "{body}");
        }
        assert_eq!(
            filled("Say \\$ARGUMENTS."),
            ("Say $ARGUMENTS.".into(), false)
        );
    }

    #[test]
    fn a_text_that_asks_for_them_a_thousand_times_stays_within_the_limit() {
        let (body, args) = ("\n Again: $ARGUMENTS.".repeat(1000), "é".repeat(500));
        let whole = fill(&body, &args, usize::MAX).0;
        assert!(whole.len() > 1_000_000 && whole.starts_with("Again: é"));
        for limit in [0, 1, 7, 8, 9, 10, 1000, 1007, 1008, 1009, 4096] {
            let (text, filled) = fill(&body, &args, limit);
            assert!(
                text.len() <= limit && text.capacity() <= limit,
                "{limit}: {}",
                text.capacity()
            );
            // The start of the same text, as far as whole characters go.
            assert!(
                whole.starts_with(&text) && limit - text.len() < 2,
                "{limit}: {}",
                text.len()
            );
            assert_eq!(filled, limit > 7, "{limit}");
        }
        // Asked for past the limit, they are not in the text: the caller still has them to give.
        assert_eq!(fill("abcd $ARGUMENTS", "x", 4), ("abcd".into(), false));
    }
}
