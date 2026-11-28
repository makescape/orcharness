//! Secret redaction applied to every journaled payload, before writing.
//! Heuristic: known token prefixes and PEM private keys.
use serde_json::Value;

pub const REDACTED: &str = "[secret expurgé]";

/// (prefix, minimum length of the token body after the prefix)
const PREFIXES: &[(&str, usize)] = &[
    ("sk-ant-", 16),
    ("sk-proj-", 16),
    ("sk-", 32),
    ("ghp_", 30),
    ("gho_", 30),
    ("github_pat_", 30),
    ("xoxb-", 20),
    ("AKIA", 16),
    ("Bearer ", 20),
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
}

pub fn redact(text: &str) -> String {
    let mut out = redact_pem(text);
    for (prefix, min) in PREFIXES {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(prefix) {
            let body_start = at + prefix.len();
            let body_len = rest[body_start..]
                .char_indices()
                .find(|(_, c)| !is_token_char(*c))
                .map_or(rest.len() - body_start, |(i, _)| i);
            // A token glued to a preceding word ("task-sk-…") is still a token.
            if body_len >= *min {
                result.push_str(&rest[..at]);
                result.push_str(REDACTED);
            } else {
                result.push_str(&rest[..body_start + body_len]);
            }
            rest = &rest[body_start + body_len..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

fn redact_pem(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        // The header line ends with LF or CRLF: a key copied from Windows is a key all the same.
        let header = &rest[start..];
        let header_end = [header.find("-----\n"), header.find("-----\r\n")]
            .into_iter()
            .flatten()
            .min()
            .map(|i| start + i);
        let is_private = header_end.is_some_and(|end| rest[start..end].contains("PRIVATE KEY"));
        if !is_private {
            out.push_str(&rest[..start + 11]);
            rest = &rest[start + 11..];
            continue;
        }
        out.push_str(&rest[..start]);
        out.push_str(REDACTED);
        // Up to the END line, or the end of the text when it is cut off.
        rest = match rest[start..].find("-----END ") {
            Some(end) => {
                let after = start + end + 9;
                match rest[after..].find("-----") {
                    Some(close) => &rest[after + close + 5..],
                    None => "",
                }
            }
            None => "",
        };
    }
    out.push_str(rest);
    out
}

/// The base64 of an image never reaches the journal: a `data:image/…;base64,`
/// URL, the `data` of an MCP image part, the `source.data` of an image block.
/// Codeharness journals its own images by sha256 (`kernel.image`); this catches what
/// an engine event or a tool result could carry anyway.
pub fn strip_images(value: &mut Value) {
    match value {
        Value::String(text) if is_image_url(text) => {
            let mime = text["data:".len()..text.find(';').unwrap_or(5)].to_owned();
            *text = format!("[image {mime} omise : {} caractères]", text.len());
        }
        Value::Array(items) => items.iter_mut().for_each(strip_images),
        Value::Object(map) => {
            if map.get("type").and_then(Value::as_str) == Some("image") {
                let source = map.get_mut("source").and_then(Value::as_object_mut);
                for data in source.into_iter().map(|s| s.get_mut("data")) {
                    omit(data);
                }
                omit(map.get_mut("data"));
            }
            map.values_mut().for_each(strip_images);
        }
        _ => {}
    }
}

/// `data:image/<type>;base64,` then base64 only, to its end.
fn is_image_url(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("data:image/") else {
        return false;
    };
    rest.split_once(";base64,").is_some_and(|(_, data)| {
        data.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
    })
}

fn omit(data: Option<&mut Value>) {
    if let Some(Value::String(text)) = data {
        *text = format!("[image omise : {} caractères]", text.len());
    }
}

pub fn redact_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            let redacted = redact(s);
            if redacted != *s {
                *s = redacted;
            }
        }
        Value::Array(items) => items.iter_mut().for_each(redact_value),
        Value::Object(map) => map.values_mut().for_each(redact_value),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base64_of_an_image_is_left_out_wherever_it_is() {
        let mut value = serde_json::json!({
            "contentItems": [
                { "type": "inputText", "text": "data:image/png;base64, in a sentence" },
                { "type": "inputImage", "imageUrl": "data:image/png;base64,iVBORw0KGgo=" },
            ],
            "content": [{ "type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png" }],
            "block": { "type": "image", "source": { "type": "base64", "data": "/9j/4AAQ" } },
            "other": { "type": "text", "data": "kept" },
        });
        strip_images(&mut value);
        assert_eq!(
            value["contentItems"][0]["text"],
            "data:image/png;base64, in a sentence"
        );
        assert_eq!(
            value["contentItems"][1]["imageUrl"],
            "[image image/png omise : 34 caractères]"
        );
        assert_eq!(value["content"][0]["data"], "[image omise : 12 caractères]");
        assert_eq!(value["content"][0]["mimeType"], "image/png");
        assert_eq!(
            value["block"]["source"]["data"],
            "[image omise : 8 caractères]"
        );
        assert_eq!(value["other"]["data"], "kept");
    }

    #[test]
    fn known_tokens_are_replaced_and_short_lookalikes_kept() {
        let text = "clé sk-ant-api03-AbCdEfGhIjKlMnOpQrStUv fin, scikit sk-learn, ghp_abcdefghijklmnopqrstuvwxyz0123456789";
        let out = redact(text);
        assert!(!out.contains("AbCdEf"));
        assert!(!out.contains("ghp_abc"));
        assert!(out.contains("sk-learn"));
        assert!(out.starts_with("clé [secret expurgé] fin"));
    }

    #[test]
    fn a_private_key_with_windows_line_ends_is_redacted() {
        let pem = "a\r\n-----BEGIN RSA PRIVATE KEY-----\r\nMIIEowIBAAKCAQEA\r\n-----END RSA PRIVATE KEY-----\r\nz";
        assert_eq!(redact(pem), format!("a\r\n{REDACTED}\r\nz"));
        // A certificate is public: left as it is, whatever its line ends.
        let cert = "-----BEGIN CERTIFICATE-----\r\nMIIB\r\n-----END CERTIFICATE-----\r\n";
        assert_eq!(redact(cert), cert);
    }

    #[test]
    fn private_keys_are_removed_even_when_cut_off() {
        let pem = "a\n-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaA\n-----END OPENSSH PRIVATE KEY-----\nz";
        assert_eq!(redact(pem), format!("a\n{REDACTED}\nz"));
        assert_eq!(
            redact("x -----BEGIN RSA PRIVATE KEY-----\nMIIE"),
            format!("x {REDACTED}")
        );
        let cert = "-----BEGIN CERTIFICATE-----\nMIIB\n";
        assert_eq!(redact(cert), cert);
    }

    #[test]
    fn nested_json_values_are_redacted() {
        let mut value = serde_json::json!({"a": ["Bearer abcdefghijklmnopqrstuvwxyz"], "n": 1});
        redact_value(&mut value);
        assert_eq!(value, serde_json::json!({"a": [REDACTED], "n": 1}));
    }
}
