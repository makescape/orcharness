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
    pub fn new(base_url: &str, api_key: String) -> Self {
        // No redirects: ureq would resend `x-api-key` to whatever host the
        // Location header names. A 3xx is returned and reported as an error.
        // A loopback base URL never goes through an environment proxy.
        let loopback = base_url.parse::<ureq::http::Uri>().is_ok_and(|u| {
            u.host().is_some_and(|h| {
                crate::proxy::is_loopback(&h.trim_matches(['[', ']']).to_ascii_lowercase())
            })
        });
        let agent = crate::proxy::agent(loopback);
        Client {
            agent,
            url: format!("{}/v1/messages", base_url.trim_end_matches('/')),
            api_key,
        }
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
