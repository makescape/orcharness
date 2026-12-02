//! Minimal client for the Anthropic Messages API.

use serde_json::Value;
use std::time::Duration;

const API_VERSION: &str = "2023-06-01";
const MAX_ATTEMPTS: u32 = 7;

pub struct Client {
    agent: ureq::Agent,
    url: String,
    api_key: String,
}

impl Client {
    pub fn new(base_url: &str, api_key: String, plain_http: bool) -> Result<Self, String> {
        let direct = direct_route(base_url, plain_http)?;
        // No redirects: ureq would resend `x-api-key` to whatever host the
        // Location header names. A 3xx is returned and reported as an error.
        // A loopback or plain http:// base URL never goes through an environment proxy.
        Ok(Client {
            agent: crate::proxy::agent(direct),
            url: format!("{}/v1/messages", base_url.trim_end_matches('/')),
            api_key,
        })
    }

    /// POST the request; retry rate limits, overload and transport errors,
    /// waiting `retry-after` when the server sends it, else an exponential
    /// backoff capped at 60 s. Other errors are returned at once.
    pub fn messages(&self, body: &Value) -> Result<Value, String> {
        let mut last_err = String::new();
        let mut wait = None;
        for attempt in 0..MAX_ATTEMPTS {
            if attempt > 0 {
                let backoff = 2u64.pow(attempt).min(60);
                std::thread::sleep(Duration::from_secs(wait.take().unwrap_or(backoff)));
            }
            let sent = self
                .agent
                .post(&self.url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", API_VERSION)
                .send_json(body);
            let mut resp = match sent {
                Ok(resp) => resp,
                Err(e) => {
                    last_err = format!("transport error: {e}");
                    continue;
                }
            };
            let status = resp.status().as_u16();
            wait = resp
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                .map(|s| s.min(120));
            let text = match resp.body_mut().read_to_string() {
                Ok(text) => text,
                Err(e) => {
                    last_err = format!("reading response: {e}");
                    continue;
                }
            };
            if status == 200 {
                return serde_json::from_str(&text).map_err(|e| format!("bad JSON response: {e}"));
            }
            last_err = format!("HTTP {status}: {text}");
            if !(status == 429 || status >= 500) {
                break;
            }
        }
        Err(last_err)
    }
}

/// The key and the task travel in clear over `http://`: allow it towards the
/// loopback (local mocks), elsewhere only with `plain_http` (a relay on the
/// host bridge that holds the real key and gets a relay token). Returns
/// whether requests bypass any environment proxy, which would see them in clear.
fn direct_route(base_url: &str, plain_http: bool) -> Result<bool, String> {
    let (https, rest) = match (
        base_url.strip_prefix("https://"),
        base_url.strip_prefix("http://"),
    ) {
        (Some(rest), _) => (true, rest),
        (None, Some(rest)) => (false, rest),
        (None, None) => {
            return Err(format!(
                "base URL must start with https:// (got {base_url})"
            ));
        }
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback =
        crate::proxy::is_loopback(&host.to_ascii_lowercase()) && !authority.contains('@');
    if https {
        Ok(loopback)
    } else if loopback || (plain_http && !authority.contains('@')) {
        Ok(true)
    } else {
        Err(format!(
            "base URL {base_url}: http:// is only allowed towards the loopback, use https:// \
             (or --allow-plain-http when the key is a relay token)"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_only_towards_loopback_unless_allowed() {
        assert_eq!(direct_route("https://api.anthropic.com", false), Ok(false));
        for url in [
            "https://LOCALHOST:8443",
            "http://127.0.0.1:8080",
            "http://localhost/x",
            "http://[::1]:9",
        ] {
            assert_eq!(direct_route(url, false), Ok(true), "{url}");
        }
        for url in [
            "http://api.example.com",
            "http://10.0.0.1:80",
            "http://127.0.0.1.evil.com",
            "http://127.0.0.1@evil.com",
            "ftp://127.0.0.1",
        ] {
            assert!(direct_route(url, false).is_err(), "{url}");
        }
        // The Docker gateway of a Harbor container, with the opt-in only.
        assert_eq!(direct_route("http://172.17.0.1:8787", true), Ok(true));
        assert_eq!(direct_route("https://api.anthropic.com", true), Ok(false));
        for url in ["http://u@172.17.0.1:8787", "ftp://172.17.0.1"] {
            assert!(direct_route(url, true).is_err(), "{url}");
        }
    }
}
