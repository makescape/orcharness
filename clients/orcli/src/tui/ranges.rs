//! Inclusive, one-based file ranges in a composer mention.
use serde_json::Value;

pub struct FileRange {
    pub path: String,
    start: usize,
    end: usize,
}

pub fn mentions(mut text: &str) -> Result<Vec<FileRange>, String> {
    let mut ranges = Vec::new();
    loop {
        text = text.trim_start();
        if text.is_empty() {
            return Ok(ranges);
        }
        let word_end = text.find(char::is_whitespace).unwrap_or(text.len());
        let mut next = word_end;
        let named = text.strip_prefix('@').and_then(|after| {
            if after.starts_with('"') {
                let mut chars = serde_json::Deserializer::from_str(after).into_iter::<String>();
                let path = chars.next()?.ok()?;
                let tail = &after[chars.byte_offset()..];
                let tail_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
                next = 1 + chars.byte_offset() + tail_end;
                let lines = tail[..tail_end].strip_prefix('#')?;
                Some((path, lines))
            } else {
                let (path, lines) = after[..word_end - 1].rsplit_once('#')?;
                Some((path.to_owned(), lines))
            }
        });
        if let Some((path, lines)) = named {
            let (start, end) = lines.split_once('-').unwrap_or((lines, lines));
            let number = |value: &str| {
                value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit())
                    .then(|| value.parse::<usize>().ok())
                    .flatten()
            };
            match (number(start), number(end)) {
                (Some(start), Some(end)) if !path.is_empty() && start > 0 && end >= start => {
                    ranges.push(FileRange { path, start, end });
                }
                _ => {
                    return Err(trf!(
                        "Invalid line range: {path}#{lines}. Use #10 or #10-20.",
                        "Plage de lignes invalide : {path}#{lines}. Utilise #10 ou #10-20."
                    ))
                }
            }
        }
        text = &text[next..];
    }
}

impl FileRange {
    pub fn block(&self, file: Value) -> Result<String, String> {
        let path = &self.path;
        let (start, end) = (self.start, self.end);
        if file["binary"] == true {
            return Err(trf!("Binary file: {path}", "Fichier binaire : {path}"));
        }
        let Some(content) = file["content"].as_str() else {
            return Err(trf!(
                "Unreadable file: {path}",
                "Fichier illisible : {path}"
            ));
        };
        let lines = content.lines();
        // A truncated preview may end inside a line: its last line is whole only when a
        // newline ends it.
        let cut = file["truncated"] == true && !content.ends_with('\n');
        if lines.clone().count().saturating_sub(usize::from(cut)) < end {
            return Err(trf!(
                "Lines {start}-{end} are unavailable in {path}",
                "Les lignes {start}-{end} sont indisponibles dans {path}"
            ));
        }
        let content = lines
            .skip(start - 1)
            .take(end - start + 1)
            .collect::<Vec<_>>()
            .join("\n");
        let name = serde_json::to_string(path).expect("a string serializes as JSON");
        let label = trf!(
            "File {name}, lines {start}-{end}",
            "Fichier {name}, lignes {start}-{end}"
        );
        Ok(text_block(&label, &content))
    }
}

pub fn text_block(label: &str, content: &str) -> String {
    let longest = content
        .split(|ch| ch != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat((longest + 1).max(3));
    format!("{label}\n{fence}\n{content}\n{fence}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A truncated preview may end inside a line: its last line is sent only when a newline
    /// ends it, and the lines before it are whole.
    #[test]
    fn the_cut_line_of_a_truncated_preview_is_never_sent_as_a_whole_one() {
        let block = |mention: &str, content: &str, truncated: bool| {
            let range = mentions(mention).unwrap().pop().unwrap();
            range.block(json!({ "binary": false, "content": content, "truncated": truncated }))
        };
        let unavailable =
            |lines: &str| Err(format!("Les lignes {lines} sont indisponibles dans a.rs"));
        assert_eq!(block("@a.rs#2", "first\npartial", true), unavailable("2-2"));
        assert_eq!(
            block("@a.rs#1-2", "first\npartial", true),
            unavailable("1-2")
        );
        assert_eq!(block("@a.rs#1", "partial", true), unavailable("1-1"));
        let sent = |lines: &str, content: &str| {
            Ok(format!(
                "Fichier \"a.rs\", lignes {lines}\n```\n{content}\n```"
            ))
        };
        assert_eq!(
            block("@a.rs#1", "first\npartial", true),
            sent("1-1", "first")
        );
        assert_eq!(
            block("@a.rs#2", "first\nsecond\n", true),
            sent("2-2", "second")
        );
        assert_eq!(block("@a.rs#2", "first\nlast", false), sent("2-2", "last"));
    }
}
