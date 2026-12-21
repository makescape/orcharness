//! xAI device authorization (RFC 8628) and locked grant refresh. A discovered
//! endpoint has to match the issuer origin before it can receive a secret.

use super::{bearer, credential_chars, Credentials, Login, CANCELLED};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, TimeDelta, Utc};
use orcharness_kernel_core::engine_env::SecretValue;
use reqwest::{redirect::Policy, Method, StatusCode, Url};
use serde::Deserialize;
use std::future::Future;
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

pub(super) const ISSUER: &str = "https://auth.x.ai";
pub(super) const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";
const SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const DISCOVERY: &str = ".well-known/openid-configuration";
const CODE_PATH: &str = "oauth2/device/code";
const RETRY_POLL: Duration = Duration::from_millis(40);
const MAX_RESPONSE: usize = 256 * 1024;
const INVALID_RESPONSE: &str = "xAI sent an invalid sign-in response.";
const EXPIRED_CODE: &str = "The Grok device code expired. Start sign-in again.";

pub(super) struct Client {
    issuer: Url,
    http: reqwest::Client,
    runtime: tokio::runtime::Runtime,
}

pub(super) enum Failure {
    InvalidGrant,
    Other(String),
}

struct Reply {
    status: StatusCode,
    body: Zeroizing<Vec<u8>>,
}

impl Reply {
    fn error_code(&self) -> Option<&str> {
        #[derive(Deserialize)]
        struct OAuthError<'a> {
            error: &'a str,
        }
        let error: OAuthError<'_> = serde_json::from_slice(&self.body).ok()?;
        Some(error.error)
    }
}

impl Client {
    pub(super) fn production() -> Result<Self, String> {
        Self::new(Url::parse(ISSUER).expect("fixed xAI origin"))
    }

    pub(super) fn new(issuer: Url) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .redirect(Policy::none())
            .no_proxy()
            .https_only(issuer.scheme() == "https")
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|_| "Cannot prepare xAI sign-in.")?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|_| "Cannot prepare xAI sign-in.")?;
        Ok(Self {
            issuer,
            http,
            runtime,
        })
    }

    pub(super) fn device_login(&self, login: &Login) -> Result<Credentials, String> {
        self.runtime
            .block_on(cancelable(login, self.login_inner(login)))
    }

    async fn login_inner(&self, login: &Login) -> Result<Credentials, String> {
        let endpoint = self.token_endpoint().await?;
        let code_endpoint = self.issuer.join(CODE_PATH).map_err(|_| INVALID_RESPONSE)?;
        let reply = self
            .request(
                Method::POST,
                code_endpoint,
                &[("client_id", CLIENT_ID), ("scope", SCOPE)],
            )
            .await?;
        if !reply.status.is_success() {
            return Err(http_error("device code", reply.status));
        }

        #[derive(Deserialize)]
        struct Device<'a> {
            user_code: &'a str,
            device_code: &'a str,
            verification_uri: &'a str,
            expires_in: u64,
            interval: Option<u64>,
        }
        let device: Device<'_> =
            serde_json::from_slice(&reply.body).map_err(|_| INVALID_RESPONSE)?;
        let page = verification_page(device.verification_uri)?;
        if !credential_chars(device.device_code)
            || !(3..=32).contains(&device.user_code.len())
            || !device
                .user_code
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            || device.expires_in == 0
        {
            return Err(INVALID_RESPONSE.into());
        }
        login.set_device_code(page.as_str(), device.user_code);
        let deadline = Instant::now() + Duration::from_secs(device.expires_in.min(30 * 60));
        let mut interval = Duration::from_secs(device.interval.unwrap_or(5).max(1));
        loop {
            let time_left = deadline.saturating_duration_since(Instant::now());
            if time_left <= interval {
                return Err(EXPIRED_CODE.into());
            }
            tokio::time::sleep(interval).await;
            let fields = [
                ("grant_type", DEVICE_GRANT),
                ("client_id", CLIENT_ID),
                ("device_code", device.device_code),
            ];
            let result = tokio::time::timeout(
                deadline.saturating_duration_since(Instant::now()),
                self.request(Method::POST, endpoint.clone(), &fields),
            )
            .await
            .map_err(|_| EXPIRED_CODE)??;
            if result.status.is_success() {
                return tokens(&result.body, None);
            }
            match result.error_code() {
                Some("authorization_pending") => {}
                Some("slow_down") => interval = interval.saturating_add(Duration::from_secs(5)),
                Some("access_denied") => return Err("Grok sign-in was declined.".into()),
                Some("expired_token") => return Err(EXPIRED_CODE.into()),
                _ => return Err(http_error("device authorization", result.status)),
            }
        }
    }

    pub(super) fn refresh(&self, token: &SecretValue) -> Result<Credentials, Failure> {
        self.runtime.block_on(async {
            let endpoint = self.token_endpoint().await.map_err(Failure::Other)?;
            let reply = self
                .request(
                    Method::POST,
                    endpoint,
                    &[
                        ("grant_type", "refresh_token"),
                        ("client_id", CLIENT_ID),
                        ("refresh_token", token.expose()),
                    ],
                )
                .await
                .map_err(Failure::Other)?;
            if reply.status.is_success() {
                return tokens(&reply.body, Some(token)).map_err(Failure::Other);
            }
            if matches!(
                reply.status,
                StatusCode::BAD_REQUEST | StatusCode::UNAUTHORIZED
            ) && matches!(reply.error_code(), Some("invalid_grant" | "invalid_token"))
            {
                return Err(Failure::InvalidGrant);
            }
            Err(Failure::Other(http_error("account refresh", reply.status)))
        })
    }

    async fn token_endpoint(&self) -> Result<Url, String> {
        let discovery = self.issuer.join(DISCOVERY).map_err(|_| INVALID_RESPONSE)?;
        let response = self.request(Method::GET, discovery, &[]).await?;
        if !response.status.is_success() {
            return Err(http_error("OIDC discovery", response.status));
        }
        #[derive(Deserialize)]
        struct Discovery<'a> {
            issuer: &'a str,
            token_endpoint: &'a str,
        }
        let config: Discovery<'_> =
            serde_json::from_slice(&response.body).map_err(|_| INVALID_RESPONSE)?;
        if config.issuer != self.issuer.as_str().trim_end_matches('/') {
            return Err("xAI OIDC discovery identified an unexpected issuer.".into());
        }
        let token = clean_url(config.token_endpoint)?;
        if token.origin() != self.issuer.origin() {
            return Err("xAI OIDC discovery identified an unexpected token host.".into());
        }
        Ok(token)
    }

    async fn request(
        &self,
        method: Method,
        url: Url,
        fields: &[(&str, &str)],
    ) -> Result<Reply, String> {
        let mut request = self
            .http
            .request(method, url)
            .header("Accept", "application/json");
        if !fields.is_empty() {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .extend_pairs(fields.iter().copied())
                .finish();
            request = request
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(body);
        }
        let mut response = request
            .send()
            .await
            .map_err(|_| "Cannot reach xAI sign-in.")?;
        let status = response.status();
        let mut body = Zeroizing::new(Vec::with_capacity(MAX_RESPONSE));
        while let Some(chunk) = response.chunk().await.map_err(|_| INVALID_RESPONSE)? {
            if chunk.len() > MAX_RESPONSE - body.len() {
                return Err(INVALID_RESPONSE.into());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(Reply { status, body })
    }
}

fn verification_page(value: &str) -> Result<Url, String> {
    let url = clean_url(value)?;
    if url.scheme() != "https"
        || !matches!(url.host_str(), Some("accounts.x.ai" | "auth.x.ai"))
        || url.port_or_known_default() != Some(443)
    {
        return Err("xAI sent an unexpected device verification address.".into());
    }
    Ok(url)
}

fn clean_url(value: &str) -> Result<Url, String> {
    let components = Url::parse(value).map_err(|_| INVALID_RESPONSE)?;
    if value.len() > 2048
        || !components.username().is_empty()
        || components.password().is_some()
        || components.fragment().is_some()
        || components.query().is_some()
        || value
            .chars()
            .any(|c| c.is_ascii_control() || c.is_whitespace())
    {
        return Err(INVALID_RESPONSE.into());
    }
    Ok(components)
}

fn http_error(step: &str, status: StatusCode) -> String {
    format!("xAI {step} failed (HTTP {}).", status.as_u16())
}

async fn cancelable<F, T>(login: &Login, future: F) -> Result<T, String>
where
    F: Future<Output = Result<T, String>>,
{
    let cancelled = async {
        while !login.is_cancelled() {
            tokio::time::sleep(RETRY_POLL).await;
        }
    };
    tokio::select! {
        biased;
        () = cancelled => Err(CANCELLED.into()),
        result = future => result,
    }
}

fn tokens(body: &[u8], old_refresh: Option<&SecretValue>) -> Result<Credentials, String> {
    #[derive(Deserialize)]
    struct Grant<'a> {
        access_token: &'a str,
        refresh_token: Option<&'a str>,
        token_type: Option<&'a str>,
        expires_in: Option<i64>,
    }
    let grant: Grant<'_> = serde_json::from_slice(body).map_err(|_| INVALID_RESPONSE)?;
    let refresh = grant
        .refresh_token
        .filter(|value| !value.is_empty())
        .or_else(|| old_refresh.map(SecretValue::expose));
    let refresh = refresh
        .filter(|token| credential_chars(token))
        .ok_or(INVALID_RESPONSE)?;
    if !bearer(grant.access_token)
        || grant
            .token_type
            .is_some_and(|kind| !kind.eq_ignore_ascii_case("bearer"))
    {
        return Err(INVALID_RESPONSE.into());
    }
    let issued = Utc::now();
    let max_age = 7 * 24 * 3600;
    let expires = grant
        .expires_in
        .filter(|seconds| (1..=max_age).contains(seconds))
        .map(|seconds| issued + TimeDelta::seconds(seconds))
        .or_else(|| jwt_expiry(grant.access_token))
        .filter(|expires| (1..=max_age).contains(&(*expires - issued).num_seconds()))
        .ok_or(INVALID_RESPONSE)?;
    Ok(Credentials {
        issued,
        expires,
        access: SecretValue::new(grant.access_token.to_owned()),
        refresh: SecretValue::new(refresh.to_owned()),
    })
}

/// Some xAI grants omit expires_in. Use only their claimed expiry for local
/// scheduling; the xAI server still authenticates the bearer on use.
fn jwt_expiry(token: &str) -> Option<DateTime<Utc>> {
    let (_, signed) = token.split_once('.')?;
    let (claims, _) = signed.split_once('.')?;
    let claims = Zeroizing::new(URL_SAFE_NO_PAD.decode(claims).ok()?);
    #[derive(Deserialize)]
    struct Expiry {
        exp: i64,
    }
    let parsed: Expiry = serde_json::from_slice(&claims).ok()?;
    DateTime::from_timestamp(parsed.exp, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_grant_without_expiry_reads_only_the_bearer_expiry_claim() {
        let until = Utc::now() + TimeDelta::minutes(15);
        let claims = json!({"exp":until.timestamp(),"email":"synthetic-private-data"});
        let fixture = format!(
            "fixture.{}.signature",
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let body = json!({"access_token":fixture,"refresh_token":"fixture-refresh-mock"});
        let credential = tokens(body.to_string().as_bytes(), None).unwrap();
        assert_eq!(credential.expires.timestamp(), until.timestamp());
    }
}
