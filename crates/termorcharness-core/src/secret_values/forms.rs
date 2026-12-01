//! The forms a known secret value may take in what a cell prints: as is,
//! reversed, in hexadecimal, in base64 (standard and URL-safe, at each of the
//! three alignments a value can have inside a longer encoded text), URL-encoded
//! and JSON-escaped.
use serde::{Deserialize, Serialize};

/// Shorter, a form would match ordinary text.
pub const MIN_FORM_CHARS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Form {
    Raw,
    Reversed,
    /// Lowercase or uppercase.
    Hex,
    Base64,
    Base64Url,
    UrlEncoded,
    Json,
}

impl Form {
    /// For the card, in the window's language.
    pub fn label(self) -> &'static str {
        match self {
            Self::Raw => "telle quelle",
            Self::Reversed => "inversée",
            Self::Hex => "en hexadécimal",
            Self::Base64 => "en base64",
            Self::Base64Url => "en base64 URL",
            Self::UrlEncoded => "encodée pour une URL",
            Self::Json => "échappée en JSON",
        }
    }

    /// For the model, in English.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Raw => "as is",
            Self::Reversed => "reversed",
            Self::Hex => "in hexadecimal",
            Self::Base64 => "in base64",
            Self::Base64Url => "in URL-safe base64",
            Self::UrlEncoded => "URL-encoded",
            Self::Json => "JSON-escaped",
        }
    }
}

const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Every form of `value` worth looking for, each text once.
pub fn forms(value: &str) -> Vec<(Form, String)> {
    let mut found: Vec<(Form, String)> = Vec::new();
    let mut add = |form: Form, text: String| {
        if text.chars().count() >= MIN_FORM_CHARS && !found.iter().any(|(_, t)| *t == text) {
            found.push((form, text));
        }
    };
    let bytes = value.as_bytes();
    add(Form::Raw, value.to_owned());
    add(Form::Reversed, value.chars().rev().collect());
    add(Form::Hex, hex(bytes, b"0123456789abcdef"));
    add(Form::Hex, hex(bytes, b"0123456789ABCDEF"));
    for (form, alphabet) in [(Form::Base64, STANDARD), (Form::Base64Url, URL_SAFE)] {
        // Encoded alone, with and without its padding; the cores below cover
        // the value anywhere in a longer encoded text.
        let alone = base64(bytes, alphabet, true);
        add(form, alone.trim_end_matches('=').to_owned());
        add(form, alone);
        for offset in 0..3 {
            add(form, base64_core(bytes, offset, alphabet));
        }
    }
    add(Form::UrlEncoded, percent(bytes, b"", true));
    add(Form::UrlEncoded, percent(bytes, b"/", true));
    add(Form::UrlEncoded, percent(bytes, b"", false));
    if let Ok(json) = serde_json::to_string(value) {
        add(Form::Json, json[1..json.len() - 1].to_owned());
    }
    found
}

fn hex(bytes: &[u8], digits: &[u8; 16]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(digits[usize::from(byte >> 4)] as char);
        out.push(digits[usize::from(byte & 0xf)] as char);
    }
    out
}

fn base64(bytes: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let at = |i: usize| u32::from(*group.get(i).unwrap_or(&0));
        let n = (at(0) << 16) | (at(1) << 8) | at(2);
        for i in 0..4 {
            if i <= group.len() {
                out.push(alphabet[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
    }
    out
}

/// The characters of the base64 of `bytes` preceded by `offset` (0 to 2) bytes
/// of any value and followed by anything: those that depend on `bytes` alone.
/// Character `i` carries bits `6i..6i+6` of the encoded stream.
fn base64_core(bytes: &[u8], offset: usize, alphabet: &[u8; 64]) -> String {
    let mut shifted = vec![0; offset];
    shifted.extend_from_slice(bytes);
    let encoded = base64(&shifted, alphabet, false);
    let start = (8 * offset).div_ceil(6);
    let end = 8 * shifted.len() / 6;
    encoded.get(start..end).unwrap_or_default().to_owned()
}

/// `%XX` for every byte but the unreserved ones and `safe` (`/` for Python's `quote`).
fn percent(bytes: &[u8], safe: &[u8], upper: bool) -> String {
    let digits: &[u8; 16] = if upper {
        b"0123456789ABCDEF"
    } else {
        b"0123456789abcdef"
    };
    let mut out = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) || safe.contains(&byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(digits[usize::from(byte >> 4)] as char);
            out.push(digits[usize::from(byte & 0xf)] as char);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(value: &str, form: Form) -> Vec<String> {
        forms(value)
            .into_iter()
            .filter(|(f, _)| *f == form)
            .map(|(_, text)| text)
            .collect()
    }

    #[test]
    fn base64_matches_the_reference_encoding() {
        assert_eq!(base64(b"", STANDARD, true), "");
        assert_eq!(base64(b"f", STANDARD, true), "Zg==");
        assert_eq!(base64(b"fo", STANDARD, true), "Zm8=");
        assert_eq!(base64(b"foo", STANDARD, true), "Zm9v");
        assert_eq!(base64(b"foob", STANDARD, false), "Zm9vYg");
        assert_eq!(base64(&[0xfb, 0xff], URL_SAFE, true), "-_8=");
        assert_eq!(base64(&[0xfb, 0xff], STANDARD, true), "+/8=");
    }

    /// Whatever precedes the value in an encoded text, one core is in its encoding.
    #[test]
    fn a_value_is_found_in_base64_at_every_alignment() {
        let value = "s3cr3t-Value-0123";
        let cores = texts(value, Form::Base64);
        for prefix in ["", "K", "KE", "KEY", "API_KEY="] {
            for suffix in ["", "\n", "xy"] {
                let text = format!("{prefix}{value}{suffix}");
                let encoded = base64(text.as_bytes(), STANDARD, true);
                assert!(
                    cores.iter().any(|core| encoded.contains(core.as_str())),
                    "{prefix:?} + value + {suffix:?}"
                );
            }
        }
        // A URL-safe text equal to a standard one is kept once, as standard.
        let url = [texts(value, Form::Base64Url), cores].concat();
        let encoded = base64(format!("ab{value}").as_bytes(), URL_SAFE, false);
        assert!(url.iter().any(|core| encoded.contains(core.as_str())));
    }

    #[test]
    fn hex_url_json_and_reversed_forms() {
        // Hex without a letter is one text in both cases.
        assert_eq!(texts("abcdefgh", Form::Hex), ["6162636465666768"]);
        assert_eq!(
            texts("zzzzzzzz", Form::Hex),
            ["7a7a7a7a7a7a7a7a", "7A7A7A7A7A7A7A7A"]
        );
        let value = "p@ss/w\"rd+12";
        assert_eq!(texts(value, Form::Reversed), ["21+dr\"w/ss@p"]);
        assert_eq!(
            texts(value, Form::UrlEncoded),
            [
                "p%40ss%2Fw%22rd%2B12",
                "p%40ss/w%22rd%2B12",
                "p%40ss%2fw%22rd%2b12"
            ]
        );
        assert_eq!(texts(value, Form::Json), ["p@ss/w\\\"rd+12"]);
        // Nothing to termorcharness: no form that repeats the value as is.
        assert!(texts("abcdefgh12", Form::UrlEncoded).is_empty());
        assert!(texts("abcdefgh12", Form::Json).is_empty());
    }
}
