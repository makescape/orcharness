//! The plan's usage limit of a Grok subscription, read where the official CLI's `/usage`
//! reads it: the billing route of the proxy that serves the model, with the same login.
//! Only the period and the share used are kept: balances and payment settings are not.
use super::super::UsageWindow;
use chrono::DateTime;
use orcharness_kernel_core::engine_env::SecretValue;
use reqwest::{redirect::Policy, StatusCode, Url};
use serde::Deserialize;
use std::time::Duration;

const PROXY: &str = "https://cli-chat-proxy.grok.com";
const PATH: &str = "/v1/billing?format=credits";
const MAX_RESPONSE: usize = 256 * 1024;
const WEEK: i64 = 7 * 1440;
const INVALID: &str = "xAI sent an unreadable usage limit.";

#[derive(Debug)]
pub(super) enum Failure {
    /// The login was refused: a managed account may renew it once.
    Rejected,
    Other(String),
}

pub(super) struct Client {
    url: Url,
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl Client {
    pub(super) fn production() -> Result<Self, String> {
        Self::new(PROXY)
    }

    pub(super) fn new(origin: &str) -> Result<Self, String> {
        let unprepared = "Cannot prepare the Grok usage limit request.";
        let url = Url::parse(&format!("{origin}{PATH}")).map_err(|_| unprepared)?;
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .https_only(url.scheme() == "https")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| unprepared)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| unprepared)?;
        Ok(Self { url, http, runtime })
    }

    pub(super) fn read(&self, token: &SecretValue) -> Result<Vec<UsageWindow>, Failure> {
        let other = |text: &str| Failure::Other(text.to_owned());
        self.runtime.block_on(async {
            let mut response = self
                .http
                .get(self.url.clone())
                .bearer_auth(token.expose())
                .header("X-XAI-Token-Auth", "xai-grok-cli")
                .header("x-grok-client-mode", "headless")
                .header("x-grok-client-version", super::CLI_VERSION)
                .header("x-grok-client-identifier", "grok-shell")
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|_| other("Cannot reach xAI to read the Grok usage limit."))?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                return Err(Failure::Rejected);
            }
            if !status.is_success() {
                return Err(Failure::Other(format!(
                    "xAI refused the Grok usage limit (HTTP {}).",
                    status.as_u16()
                )));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| other(INVALID))? {
                if chunk.len() > MAX_RESPONSE - body.len() {
                    return Err(other(INVALID));
                }
                body.extend_from_slice(&chunk);
            }
            windows(&body).map_err(Failure::Other)
        })
    }
}

/// The plan's window. A week takes the name Claude gives its own (`seven_day`), which every
/// client already words; another period keeps the provider's name and its length.
pub(super) fn windows(body: &[u8]) -> Result<Vec<UsageWindow>, String> {
    #[derive(Deserialize)]
    struct Reply {
        config: Config,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Config {
        current_period: Option<Period>,
        credit_usage_percent: Option<f64>,
    }
    #[derive(Deserialize)]
    struct Period {
        start: String,
        end: String,
    }
    let config = serde_json::from_slice::<Reply>(body)
        .map_err(|_| INVALID)?
        .config;
    let Some(period) = config.current_period else {
        return Err("xAI reports no usage limit for this Grok plan.".into());
    };
    let at = |text: &str| DateTime::parse_from_rfc3339(text).map_err(|_| INVALID);
    let (start, end) = (at(&period.start)?, at(&period.end)?);
    let minutes = (end - start).num_minutes();
    if minutes <= 0 {
        return Err(INVALID.into());
    }
    let limit = if minutes == WEEK { "seven_day" } else { "grok" };
    Ok(vec![UsageWindow {
        id: limit.into(),
        limit: limit.into(),
        minutes: Some(minutes),
        used: config
            .credit_usage_percent
            .filter(|used| used.is_finite() && *used >= 0.0),
        resets_at_ms: Some(end.timestamp_millis()),
    }])
}
