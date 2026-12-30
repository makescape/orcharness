//! What the user typed after `/skill:name`, put where the text of an extension asks for it, as
//! Claude Code does (`$ARGUMENTS`). Shared by the Kernel and Bash, which give the same text for
//! the same message.

/// `body` with every `$ARGUMENTS` replaced by `args`, and whether there was one. `\$ARGUMENTS` is
/// the word itself, `$ARGUMENTS_X` and `$ARGUMENTS[0]` are other words. What the user typed is
/// never read for another one.
pub fn fill(body: &str, args: &str) -> (String, bool) {
    const WORD: &str = "$ARGUMENTS";
    let mut out = String::with_capacity(body.len() + args.len());
    let (mut rest, mut filled) = (body, false);
    while let Some(at) = rest.find(WORD) {
        let after = &rest[at + WORD.len()..];
        let other =
            after.starts_with(|c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '['));
        match rest[..at].strip_suffix('\\') {
            _ if other => out.push_str(&rest[..at + WORD.len()]),
            Some(before) => {
                out.push_str(before);
                out.push_str(WORD);
            }
            None => {
                out.push_str(&rest[..at]);
                out.push_str(args);
                filled = true;
            }
        }
        rest = after;
    }
    out.push_str(rest);
    (out, filled)
}

#[cfg(test)]
mod tests {
    use super::fill;

    #[test]
    fn arguments_go_where_the_text_asks_for_them() {
        let filled = |body: &str| fill(body, "a $ARGUMENTS b");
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
}
