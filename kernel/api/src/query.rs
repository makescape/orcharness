//! Query strings: strict form decoding, bounded numbers, time windows.
use crate::reply::Fault;
use orcharness_kernel_core::analysis;
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

fn hex(byte: u8) -> Option<u8> {
    (byte as char).to_digit(16).map(|d| d as u8)
}

/// `application/x-www-form-urlencoded` value; `None` if not UTF-8 or malformed.
fn decode(text: &str) -> Option<String> {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        out.push(match byte {
            b'+' => b' ',
            b'%' => hex(bytes.next()?)? << 4 | hex(bytes.next()?)?,
            other => other,
        });
    }
    String::from_utf8(out).ok()
}

pub struct Query(Vec<(String, String)>);

impl Query {
    pub fn parse(raw: Option<&str>) -> Result<Self, Fault> {
        let mut pairs = Vec::new();
        for pair in raw.unwrap_or_default().split('&').filter(|p| !p.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match (decode(key), decode(value)) {
                (Some(key), Some(value)) => pairs.push((key, value)),
                _ => {
                    return Err(Fault::bad_query(
                        "query string is not valid UTF-8 form encoding",
                    ))
                }
            }
        }
        Ok(Self(pairs))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    pub fn number<T: std::str::FromStr + PartialOrd>(
        &self,
        key: &str,
        default: T,
        max: T,
    ) -> Result<T, Fault> {
        match self.get(key) {
            None => Ok(default),
            Some(text) => match text.parse::<T>() {
                Ok(n) if n <= max => Ok(n),
                _ => Err(Fault::bad_query(format!(
                    "`{key}` must be a number no greater than the limit"
                ))),
            },
        }
    }

    pub fn since(&self) -> Result<Option<i64>, Fault> {
        analysis::window_start(self.get("since").unwrap_or("24h"), now_ms())
            .map_err(|e| Fault::bad_query(format!("`since`: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_values_are_decoded_strictly() {
        assert_eq!(decode("a+b%20c%C3%A9").as_deref(), Some("a b cé"));
        assert_eq!(decode("%"), None);
        assert_eq!(decode("%zz"), None);
        assert_eq!(decode("%ff"), None);
    }
}
