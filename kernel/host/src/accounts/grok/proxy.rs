//! Reads what the Grok proxy says of a subscription, with the same login as its turns:
//! the plan's usage limit and the model catalog. One short request, nothing of the answer
//! or of the token in an error.
use super::{AccountId, SIGN_IN};
use orcharness_kernel_core::engine_env::SecretValue;
use reqwest::{redirect::Policy, StatusCode, Url};
use std::{path::Path, time::Duration};

const ORIGIN: &str = "https://cli-chat-proxy.grok.com";
const MAX_RESPONSE: usize = 256 * 1024;

#[derive(Debug)]
pub(super) enum Failure {
    /// The login was refused: a managed account may renew it once.
    Rejected,
    /// No usable login, or nobody answered: a turn would fail the same way.
    Unavailable(String),
    /// The proxy answered, but not with what was asked.
    Refused(String),
}

impl Failure {
    pub(super) fn text(self) -> String {
        match self {
            Self::Rejected => SIGN_IN.into(),
            Self::Unavailable(text) | Self::Refused(text) => text,
        }
    }
}

pub(super) struct Client {
    origin: Url,
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

impl Client {
    pub(super) fn production() -> Result<Self, Failure> {
        Self::new(ORIGIN)
    }

    pub(super) fn new(origin: &str) -> Result<Self, Failure> {
        let unprepared = || Failure::Unavailable("Cannot prepare the request to xAI.".into());
        let origin = Url::parse(origin).map_err(|_| unprepared())?;
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .https_only(origin.scheme() == "https")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| unprepared())?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| unprepared())?;
        Ok(Self {
            origin,
            http,
            runtime,
        })
    }

    fn get(&self, token: &SecretValue, path: &str, what: &str) -> Result<Vec<u8>, Failure> {
        let unreadable = || Failure::Refused(format!("xAI sent an unreadable {what}."));
        let url = self.origin.join(path).map_err(|_| unreadable())?;
        self.runtime.block_on(async {
            let mut response = self
                .http
                .get(url)
                .bearer_auth(token.expose())
                .header("X-XAI-Token-Auth", "xai-grok-cli")
                .header("x-grok-client-mode", "headless")
                .header("x-grok-client-version", super::CLI_VERSION)
                .header("x-grok-client-identifier", "grok-shell")
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|_| {
                    Failure::Unavailable(format!("Cannot reach xAI to read the Grok {what}."))
                })?;
            let status = response.status();
            if status == StatusCode::UNAUTHORIZED {
                return Err(Failure::Rejected);
            }
            if !status.is_success() {
                return Err(Failure::Refused(format!(
                    "xAI refused the Grok {what} (HTTP {}).",
                    status.as_u16()
                )));
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| unreadable())? {
                if chunk.len() > MAX_RESPONSE - body.len() {
                    return Err(unreadable());
                }
                body.extend_from_slice(&chunk);
            }
            Ok(body)
        })
    }

    /// `path` with the login of `account`. A managed login is renewed once when it is refused;
    /// the CLI's is renewed by the CLI alone.
    pub(super) fn read(
        &self,
        data_dir: &Path,
        account: &AccountId,
        path: &str,
        what: &str,
    ) -> Result<Vec<u8>, Failure> {
        let access = |rejected: Option<&SecretValue>| {
            super::access(data_dir, account, rejected).map_err(Failure::Unavailable)
        };
        let token = access(None)?;
        match self.get(&token, path, what) {
            Err(Failure::Rejected) => self.get(&access(Some(&token))?, path, what),
            read => read,
        }
    }
}
