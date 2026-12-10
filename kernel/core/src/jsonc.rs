//! JSONC, as OpenCode writes `opencode.jsonc` (and accepts in `opencode.json`): JSON with
//! comments and trailing commas. One reader for the OpenCode engine's configuration and
//! the MCP servers OpenCode's files declare.

/// `text` without what JSONC adds to JSON: `//` comments (to the end of the line, `\n` or a
/// lone `\r`) and `/* */` ones outside strings, and a comma before a closing `}` or `]`.
/// Plain JSON comes back as it was; a `/*` never closed is no document (`None`).
pub fn without_jsonc(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => out.extend(chars.next()),
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' || c == '\r' {
                        out.push(c);
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let (mut last, mut closed) = ('\0', false);
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        closed = true;
                        break;
                    }
                    last = c;
                }
                if !closed {
                    return None;
                }
                out.push(' ');
            }
            (c @ ('}' | ']'), _) => {
                // A trailing comma: the last character kept before this one, spaces aside.
                let kept = out.trim_end().len();
                if out[..kept].ends_with(',') {
                    out.truncate(kept - 1);
                }
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    #[test]
    fn jsonc_comes_back_as_json_and_json_as_it_was() {
        let plain = r#"{"a": ["x // y", "\"/*\""], "b": {}}"#;
        assert_eq!(without_jsonc(plain).as_deref(), Some(plain));
        let jsonc = "{\n  // c\n  \"a\": [1, 2, ], /* d */ \"b\": {\"c\": 3,\n},\n}";
        let value: Value = serde_json::from_str(&without_jsonc(jsonc).unwrap()).unwrap();
        assert_eq!(value, json!({ "a": [1, 2], "b": { "c": 3 } }));
        // A lone carriage return ends a line comment: the next line is read.
        let classic = "{\"a\": 1, // c\r\"b\": 2}";
        let value: Value = serde_json::from_str(&without_jsonc(classic).unwrap()).unwrap();
        assert_eq!(value, json!({ "a": 1, "b": 2 }));
        // A comment never closed is no document, whatever came before it.
        assert_eq!(without_jsonc("{\"a\": 1} /* never closed"), None);
    }
}
