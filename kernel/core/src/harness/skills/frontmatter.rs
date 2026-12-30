//! The front matter of a `SKILL.md` (Agent Skills, https://agentskills.io/specification):
//! YAML between two `---` lines, with `name` and `description` required. Only what the
//! specification writes is read, without a YAML library: one key per line at the top
//! level, a value plain, quoted, or a block (`|`, `>`), and indented lines beneath a key
//! (a map such as `metadata`, or the rest of a value). Anything else is a warning for
//! the user, never a stop.

/// What orcharness uses of the front matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::harness) struct Frontmatter {
    pub name: String,
    pub description: String,
    /// `disable-model-invocation: true` (Claude Code's key): only the user's
    /// `/skill:name` brings the skill, the model is never told of it.
    pub disable_model_invocation: bool,
}

/// Bounds of the specification.
const NAME_LIMIT: usize = 64;
const DESCRIPTION_LIMIT: usize = 1024;

/// The strict header required by a bound orchestration package.
pub(in crate::harness) fn parse(text: &str, folder: &str) -> Result<Frontmatter, String> {
    let (front, warnings) = parse_with_warnings(text, folder)?;
    match warnings.into_iter().next() {
        Some(warning) => Err(warning),
        None => Ok(front),
    }
}

/// [`parse_with_warnings`], for a reader that shows no warning.
pub(in crate::harness) fn parse_lenient(text: &str, folder: &str) -> Result<Frontmatter, String> {
    parse_with_warnings(text, folder).map(|(front, _)| front)
}

/// Read a user or project skill. A valid name stays usable when it differs from
/// the folder, and a long description is cut for display.
pub(super) fn parse_with_warnings(
    text: &str,
    folder: &str,
) -> Result<(Frontmatter, Vec<String>), String> {
    let (fields, _) = split(text)?;
    let field = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let name = field("name").ok_or("name is missing from the header")?;
    let mut description = field("description").ok_or("description is missing from the header")?;
    check_name_format(&name)?;
    let mut warnings = Vec::new();
    if name != folder {
        warnings.push(format!(
            "name \"{name}\" differs from its folder \"{folder}\""
        ));
    }
    if let Some((end, _)) = description.char_indices().nth(DESCRIPTION_LIMIT) {
        description.truncate(end);
        warnings.push(format!(
            "description longer than {DESCRIPTION_LIMIT} characters"
        ));
    }
    let disable_model_invocation = field("disable-model-invocation").as_deref() == Some("true");
    Ok((
        Frontmatter {
            name,
            description,
            disable_model_invocation,
        },
        warnings,
    ))
}

/// The top-level keys of the front matter of `text` with their values, then the text
/// after it; why not, in French, for the user. Shared with the declared agents, whose
/// files are written the same way. A block sequence (`- a` lines beneath a key) is its
/// items, one per line, each with its `- `.
pub(in crate::harness) fn split(text: &str) -> Result<(Vec<(String, String)>, String), String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err("no YAML header: the first line must be ---".into());
    }
    let mut header = Vec::new();
    let mut closed = false;
    for line in lines.by_ref() {
        if matches!(line.trim_end(), "---" | "...") {
            closed = true;
            break;
        }
        header.push(line);
    }
    if !closed {
        return Err("YAML header not closed: the --- line is missing".into());
    }
    let body = lines.collect::<Vec<_>>().join("\n");
    Ok((fields(&header)?, body))
}

/// `name`: 1 to 64 of `a-z`, `0-9` and `-`, neither first nor last nor doubled.
pub(in crate::harness) fn check_name_format(name: &str) -> Result<(), String> {
    let allowed = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if name.len() > NAME_LIMIT
        || !allowed
        || name.starts_with('-')
        || name.ends_with('-')
        || name.contains("--")
    {
        return Err(format!(
            "invalid name \"{name}\": 1 to {NAME_LIMIT} characters among a-z, 0-9 and -, with no - at the start, at the end or doubled"
        ));
    }
    Ok(())
}

/// The top-level keys with their values; a nested map stays raw text, unused here.
fn fields(header: &[&str]) -> Result<Vec<(String, String)>, String> {
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut index = 0;
    while index < header.len() {
        let line = header[index];
        index += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            return Err(format!("header line {} badly indented", index + 1));
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(format!(
                "header line {} unreadable: key: value expected",
                index + 1
            ));
        };
        let key = key.trim().to_owned();
        if key.is_empty() || key.contains(char::is_whitespace) {
            return Err(format!("header line {}: invalid key", index + 1));
        }
        if fields.iter().any(|(k, _)| *k == key) {
            return Err(format!("key {key} appears twice in the header"));
        }
        // The lines beneath the key, indented or blank, belong to it.
        let start = index;
        while index < header.len()
            && (header[index].trim().is_empty() || header[index].starts_with([' ', '\t']))
        {
            index += 1;
        }
        let value = scalar(value.trim(), &header[start..index])
            .map_err(|reason| format!("{key}: {reason}"))?;
        fields.push((key, value));
    }
    Ok(fields)
}

/// A value: `inline`, after the key, and `more`, the lines beneath it.
fn scalar(inline: &str, more: &[&str]) -> Result<String, String> {
    let rest: Vec<&str> = more.iter().map(|l| l.trim()).collect();
    let items: Vec<&str> = rest.iter().copied().filter(|l| !l.is_empty()).collect();
    let sequence = |l: &&str| l.starts_with("- ") || *l == "-";
    if inline.is_empty() && !items.is_empty() && items.iter().all(sequence) {
        return Ok(items.join("\n"));
    }
    if let Some(style) = inline.chars().next().filter(|c| matches!(c, '|' | '>')) {
        let lines = rest.iter().copied();
        let text = match style {
            '|' => lines.collect::<Vec<_>>().join("\n"),
            _ => fold(lines),
        };
        return Ok(text.trim().to_owned());
    }
    if let Some(quote) = inline.chars().next().filter(|c| matches!(c, '"' | '\'')) {
        return quoted(&join(&inline[1..], &rest), quote);
    }
    // A plain value, maybe going on beneath; a ` #` starts a comment.
    let plain = match inline.find(" #") {
        Some(at) => &inline[..at],
        None => inline,
    };
    Ok(join(plain, &rest).trim().to_owned())
}

/// A quoted value, `text` after its opening `quote`: up to the closing one, after which
/// only a comment may follow. `''` in single quotes, `\"`, `\\` and `\n` in double quotes.
fn quoted(text: &str, quote: char) -> Result<String, String> {
    let mut value = String::new();
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote == '"' => match chars.next() {
                Some('n') => value.push('\n'),
                Some('t') => value.push('\t'),
                Some(other) => value.push(other),
                None => break,
            },
            c if c == quote => {
                if quote == '\'' && chars.as_str().starts_with('\'') {
                    chars.next();
                    value.push('\'');
                    continue;
                }
                let after = chars.as_str().trim_start();
                if !after.is_empty() && !after.starts_with('#') {
                    return Err(format!("text after the value between {quote}"));
                }
                return Ok(value);
            }
            c => value.push(c),
        }
    }
    Err(format!("{quote} not closed"))
}

/// Lines joined by a space, blank ones left out.
fn join(first: &str, rest: &[&str]) -> String {
    std::iter::once(first.trim())
        .chain(rest.iter().copied())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `>`: lines joined by a space, a blank line kept as a line break.
fn fold<'a>(lines: impl Iterator<Item = &'a str>) -> String {
    let mut text = String::new();
    for line in lines {
        if line.is_empty() {
            text.push('\n');
        } else {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push(' ');
            }
            text.push_str(line);
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> Frontmatter {
        parse(text, "review").unwrap()
    }

    #[test]
    fn the_specification_examples_are_read() {
        let plain =
            ok("---\nname: review\ndescription: Reviews a diff. Use it for a review.\n---\n# Body");
        assert_eq!(plain.name, "review");
        assert_eq!(plain.description, "Reviews a diff. Use it for a review.");
        let full = ok("---\nname: review\ndescription: >\n  Reviews a diff,\n  file by file.\nlicense: Apache-2.0\nmetadata:\n  author: example-org\n  version: \"1.0\"\nallowed-tools: Bash(git:*) Read\n---\n");
        assert_eq!(full.description, "Reviews a diff, file by file.");
        let quoted =
            ok("---\nname: \"review\"\ndescription: 'It''s a \"review\"' # a comment\n---\n");
        assert_eq!(quoted.description, "It's a \"review\"");
        let escaped = ok("---\nname: review\ndescription: \"A \\\"b\\\" # not a comment\"\n---\n");
        assert_eq!(escaped.description, "A \"b\" # not a comment");
        let literal =
            ok("\u{feff}---\r\nname: review\r\ndescription: |\r\n  One.\r\n  Two.\r\n---\r\n");
        assert_eq!(literal.description, "One.\nTwo.");
        let comment =
            ok("---\n# a comment\nname: review # the name\ndescription: Plain\n  and long\n---\n");
        assert_eq!(
            (comment.name.as_str(), comment.description.as_str()),
            ("review", "Plain and long")
        );
    }

    #[test]
    fn what_breaks_the_specification_says_why() {
        let err = |text: &str| parse(text, "review").unwrap_err();
        assert!(err("# No header\n").contains("first line"));
        assert!(err("---\nname: review\n").contains("not closed"));
        assert!(err("---\ndescription: d\n---\n").contains("name is missing"));
        assert!(err("---\nname: review\n---\n").contains("description is missing"));
        assert!(err("---\nname: review\ndescription:\n---\n").contains("description is missing"));
        assert!(err("---\nname: Review\ndescription: d\n---\n").contains("invalid"));
        assert!(err("---\nname: re--view\ndescription: d\n---\n").contains("invalid"));
        assert!(err("---\nname: other\ndescription: d\n---\n").contains("differs from its folder"));
        assert!(err("---\nname: review\nname: review\ndescription: d\n---\n").contains("twice"));
        assert!(err("---\nname review\ndescription: d\n---\n").contains("unreadable"));
        assert!(err("---\nname: review\ndescription: \"open\n---\n").contains("not closed"));
        let long = format!(
            "---\nname: review\ndescription: {}\n---\n",
            "x".repeat(1025)
        );
        assert!(err(&long).contains("1024"));
        assert!(parse(
            &format!("---\nname: {0}\ndescription: d\n---\n", "a".repeat(65)),
            &"a".repeat(65)
        )
        .is_err());
    }
}
