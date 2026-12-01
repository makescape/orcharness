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
    pub fn new(base_url: &str, api_key: String) -> Result<Self, String> {
        let local = is_loopback_http(base_url)?;
        // No redirects: ureq would resend `x-api-key` to whatever host the
        // Location header names. A 3xx is returned and reported as an error.
        let mut config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .timeout_global(Some(Duration::from_secs(600)));
        if local {
            // A local mock must stay local: no HTTP(S)_PROXY from the environment.
            config = config.proxy(None);
        }
        Ok(Client {
            agent: config.build().into(),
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

/// The key and the task travel in clear over `http://`: allow it only towards
/// the loopback (local mocks). Returns whether the URL is a loopback HTTP one.
fn is_loopback_http(base_url: &str) -> Result<bool, String> {
    if base_url.starts_with("https://") {
        return Ok(false);
    }
    let Some(rest) = base_url.strip_prefix("http://") else {
        return Err(format!(
            "base URL must start with https:// (got {base_url})"
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback = host == "localhost"
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if loopback && !authority.contains('@') {
        Ok(true)
    } else {
        Err(format!(
            "base URL {base_url}: http:// is only allowed towards the loopback, use https://"
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_only_towards_loopback() {
        assert_eq!(is_loopback_http("https://api.anthropic.com"), Ok(false));
        for url in [
            "http://127.0.0.1:8080",
            "http://localhost/x",
            "http://[::1]:9",
        ] {
            assert_eq!(is_loopback_http(url), Ok(true), "{url}");
        }
        for url in [
            "http://api.example.com",
            "http://10.0.0.1:80",
            "http://127.0.0.1.evil.com",
            "http://127.0.0.1@evil.com",
            "ftp://127.0.0.1",
        ] {
            assert!(is_loopback_http(url).is_err(), "{url}");
        }
    }
}
