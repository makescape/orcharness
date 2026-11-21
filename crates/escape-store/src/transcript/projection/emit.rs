//! Building blocks shared by the projections: one event gives entries that
//! carry its `seq`, time and turn, and texts capped at [`MAX_TEXT`].
use crate::journal::Event;
use crate::transcript::model::{Block, Entry, Role};
use crate::transcript::{FORMAT, MAX_TEXT};
use serde_json::Value;

/// Entries made from one event.
pub(super) struct Emit<'a> {
    pub event: &'a Event,
}

impl Emit<'_> {
    pub fn entry(&self, role: Role, content: Vec<Block>) -> Entry {
        Entry {
            v: FORMAT,
            seq: self.event.seq,
            ts_ms: self.event.ts_ms,
            turn: self.event.turn,
            role,
            message: None,
            content,
        }
    }

    pub fn text(&self, role: Role, text: &str) -> Entry {
        self.entry(role, vec![Block::Text { text: capped(text) }])
    }

    /// A notice named after the journal kind of the event.
    pub fn notice(&self, text: String) -> Entry {
        self.entry(
            Role::System,
            vec![Block::Notice {
                kind: self.event.kind.clone(),
                text,
            }],
        )
    }

    /// A notice of its own kind, for an event that says more than one thing.
    pub fn notice_as(&self, kind: &str, text: String) -> Entry {
        self.entry(
            Role::System,
            vec![Block::Notice {
                kind: kind.into(),
                text,
            }],
        )
    }

    pub fn result(&self, id: &str, status: &str, output: &str, error: Option<String>) -> Entry {
        self.entry(
            Role::Tool,
            vec![Block::ToolResult {
                tool_use_id: id.into(),
                status: status.into(),
                output: capped(output),
                error,
                images: Vec::new(),
            }],
        )
    }
}

pub(super) fn capped(text: &str) -> String {
    if text.len() <= MAX_TEXT {
        return text.to_owned();
    }
    let mut end = MAX_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[… {} bytes truncated, full text in the journal]",
        &text[..end],
        text.len() - end
    )
}

pub(super) fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// Text of a field that may be a string, an array of strings or of `{text}`.
pub(super) fn flat_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|item| match item {
                Value::String(s) => s.clone(),
                other => str_of(other, "text").to_owned(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_texts_are_capped_on_a_char_boundary() {
        let text = "é".repeat(MAX_TEXT);
        let out = capped(&text);
        assert!(out.len() < text.len());
        assert!(out.ends_with("bytes truncated, full text in the journal]"));
        assert_eq!(capped("court"), "court");
    }
}
