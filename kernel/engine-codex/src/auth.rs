//! Sign in with ChatGPT, driven through app-server `account/*` methods.
use super::client::{AppServer, ClientError, Message};
use orcharness_kernel_core::conversation::Owner;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Default time allowed for a user to complete the ChatGPT sign-in flow.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// The Linux CLI signs in inside a profile with no listening ports. The local
/// daemon also defaults to device codes until a client requests a browser.
pub const DEVICE_CODE_ONLY: bool = cfg!(target_os = "linux");
const SHORT: Duration = Duration::from_secs(30);

/// Authentication metadata returned by the app-server, without tokens.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// `chatgpt`, `apiKey`, … ; `None` when signed out.
    pub kind: Option<String>,
    /// Account address reported by the server, if present.
    pub email: Option<String>,
    /// Plan type reported by the server, if present.
    pub plan: Option<String>,
    /// Whether the app-server requires OpenAI authentication, defaulting to true.
    pub requires_openai_auth: bool,
}

impl Account {
    /// Whether the current account uses a ChatGPT login.
    pub fn is_chatgpt(&self) -> bool {
        self.kind.as_deref() == Some("chatgpt")
    }
}

/// Reads the current account without asking Codex to refresh its credential.
pub fn account(server: &mut AppServer) -> Result<Account, ClientError> {
    let result = server.request("account/read", json!({ "refreshToken": false }), SHORT)?;
    let account = result.get("account").filter(|a| !a.is_null());
    let text = |key: &str| {
        account
            .and_then(|a| a.get(key))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    Ok(Account {
        kind: text("type"),
        email: text("email"),
        plan: text("planType"),
        requires_openai_auth: result
            .get("requiresOpenaiAuth")
            .and_then(Value::as_bool)
            .unwrap_or(true),
    })
}

/// The account the server runs on, as a conversation names its own: `None` for an API key, and
/// when the user of the workspace cannot be told. `account/read` says who it is from a later
/// version than the oldest one the harness runs (0.164.0); before, a borrowed token does.
pub fn owner(server: &mut AppServer) -> Result<Option<Owner>, ClientError> {
    let read = server.request("account/read", json!({ "refreshToken": false }), SHORT)?;
    if read["account"]["type"] != "chatgpt" {
        return Ok(None);
    }
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let account = text(&read["workspaceRouting"]["chatgptAccountId"]);
    let group = text(&read["userId"]);
    let borrowed = server.borrowed_login.as_ref().and_then(CliLogin::owner);
    // What the server says of itself is never set aside for what the token says.
    let borrowed = borrowed.filter(|owner| {
        account.as_ref().is_none_or(|id| *id == owner.account)
            && group.as_ref().is_none_or(|id| *id == owner.group)
    });
    Ok(match (account, group) {
        (Some(account), Some(group)) => Some(Owner { account, group }),
        _ => borrowed,
    })
}

/// The ChatGPT login of the Codex CLI. Only the access token leaves `auth.json`:
/// the refresh token is single-use and stays with the CLI, its only user.
#[derive(Clone, PartialEq)]
pub struct CliLogin {
    /// Borrowed access token passed to app-server for the session.
    pub access_token: String,
    /// Codex account identifier that accompanies the borrowed token.
    pub account_id: String,
}

/// Never the token nor the account: a configuration holding a login may be printed.
impl std::fmt::Debug for CliLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("CliLogin { .. }")
    }
}

/// Why a login handed over without its refresh token ([`crate::CodexConfig::given_login`])
/// stops serving: nothing here can renew it.
pub const GIVEN_LOGIN_EXPIRED: &str =
    "ChatGPT access token expired: given without a refresh token \
     (--codex-login-file), orcharness does not renew it; run again with a fresh token";

/// Where the Codex CLI keeps its login.
pub fn cli_home() -> Option<PathBuf> {
    std::env::var_os("CODEX_HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from)
        .or_else(|| orcharness_kernel_platform::home_dir().map(|home| home.join(".codex")))
}

/// `None` for an API key, or when the CLI keeps its tokens in the system keyring.
pub fn read_cli_login(home: &Path) -> Option<CliLogin> {
    let text = std::fs::read_to_string(home.join("auth.json")).ok()?;
    let auth: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    if auth.get("auth_mode").and_then(Value::as_str) != Some("chatgpt") {
        return None;
    }
    let token = |key: &str| {
        auth["tokens"]
            .get(key)?
            .as_str()
            .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
            .map(str::to_owned)
    };
    Some(CliLogin {
        access_token: token("access_token")?,
        account_id: token("account_id")?,
    })
}

/// The claims of a JWT; its signature is the server's business.
fn jwt_claims(token: &str) -> Option<Value> {
    let (mut bytes, mut buffer, mut bits) = (Vec::new(), 0u32, 0u32);
    for c in token.split('.').nth(1)?.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    serde_json::from_slice(&bytes).ok()
}

impl CliLogin {
    /// UTC expiry, in seconds since the Unix epoch, when the token declares one.
    pub fn expiry(&self) -> Option<i64> {
        jwt_claims(&self.access_token)?.get("exp")?.as_i64()
    }

    /// The account the token was given to, when it says all of it and agrees with the file.
    fn owner(&self) -> Option<Owner> {
        let claims = jwt_claims(&self.access_token)?;
        let auth = claims.get("https://api.openai.com/auth")?;
        let text = |key: &str| {
            let value = auth.get(key).and_then(Value::as_str);
            value.filter(|text| !text.is_empty()).map(str::to_owned)
        };
        Some(Owner {
            account: text("chatgpt_account_id").filter(|id| *id == self.account_id)?,
            group: text("chatgpt_user_id").or_else(|| text("user_id"))?,
        })
    }

    /// An unreadable expiry counts as valid: Codex then asks for a refresh itself.
    pub fn expires_within(&self, margin: Duration) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        self.expiry()
            .is_some_and(|exp| exp <= now + margin.as_secs() as i64)
    }

    /// Answer to `account/chatgptAuthTokens/refresh`.
    pub fn refreshed(&self) -> Value {
        json!({
            "accessToken": self.access_token,
            "chatgptAccountId": self.account_id,
            "chatgptPlanType": null,
        })
    }
}

/// App-server without a login of its own gets the CLI's for this connection: nothing
/// is written, and it asks for a new token when this one expires. The caller checks
/// first that the home has no login ([`account`]), before the CLI's is read or renewed.
pub fn borrow_cli_login(server: &mut AppServer, login: &CliLogin) -> Result<(), ClientError> {
    let mut params = login.refreshed();
    params["type"] = json!("chatgptAuthTokens");
    server
        .request("account/login/start", params, SHORT)
        .map_err(|error| match error {
            ClientError::Rpc {
                method,
                code,
                message,
            } => ClientError::Rpc {
                method,
                code,
                message: message.replace(&login.access_token, "[redacted]"),
            },
            other => other,
        })?;
    server.borrowed_login = Some(login.clone());
    Ok(())
}

/// What the user must do to finish signing in.
#[derive(Debug, Clone, PartialEq)]
pub enum LoginPrompt {
    /// Open this URL; Codex listens on localhost for the OAuth callback.
    Browser {
        /// Authorization URL to open on the machine running app-server.
        url: String,
    },
    /// Open `url` on any device and enter `code`.
    DeviceCode {
        /// Verification URL where the user enters the code.
        url: String,
        /// Device code to enter on the verification page.
        code: String,
    },
}

/// Sign-in failed before an authenticated account could be returned.
#[derive(Debug, thiserror::Error)]
pub enum LoginError {
    /// The app-server exchange could not be completed.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The app-server response did not contain the expected sign-in details.
    #[error("unexpected login answer: {0}")]
    Unexpected(String),
    /// The server reported that sign-in could not finish.
    #[error("ChatGPT sign-in refused or interrupted: {0}")]
    Failed(String),
    /// The user did not complete sign-in within the stated number of minutes.
    #[error("sign-in not finished after {0} min: cancelled")]
    TimedOut(u64),
    /// Sign-in was cancelled by the caller.
    #[error("ChatGPT sign-in cancelled")]
    Cancelled,
}

/// Starts the ChatGPT login, hands the prompt to `show`, then waits for
/// `account/login/completed`. On timeout the login is cancelled server-side.
pub fn login(
    server: &mut AppServer,
    device_code: bool,
    timeout: Duration,
    show: impl FnOnce(&LoginPrompt),
) -> Result<Account, LoginError> {
    login_cancellable(
        server,
        device_code,
        timeout,
        &AtomicBool::new(false),
        show,
        || {},
    )
}

/// [`login`], stopped early when `cancelled` is set (the desktop window). `authorized`
/// runs once ChatGPT accepted the sign-in, before the account is read: its prompt is
/// spent from then on.
pub fn login_cancellable(
    server: &mut AppServer,
    device_code: bool,
    timeout: Duration,
    cancelled: &AtomicBool,
    show: impl FnOnce(&LoginPrompt),
    authorized: impl FnOnce(),
) -> Result<Account, LoginError> {
    let kind = if device_code {
        "chatgptDeviceCode"
    } else {
        "chatgpt"
    };
    if cancelled.load(Ordering::Relaxed) {
        return Err(LoginError::Cancelled);
    }
    let started = server.request("account/login/start", json!({ "type": kind }), SHORT)?;
    // Neither the callback state nor the one-time code belongs in an error or trace.
    let field = |key: &str| {
        started
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty() && !value.chars().any(char::is_control))
            .map(str::to_owned)
    };
    let login_id =
        field("loginId").ok_or_else(|| LoginError::Unexpected("missing login id".into()))?;
    let prompt = match (
        field("authUrl"),
        field("verificationUrl"),
        field("userCode"),
    ) {
        (Some(url), _, _) if !device_code && url.starts_with("https://") => {
            LoginPrompt::Browser { url }
        }
        (_, Some(url), Some(code)) if device_code && url.starts_with("https://") => {
            LoginPrompt::DeviceCode { url, code }
        }
        _ => return Err(LoginError::Unexpected("invalid sign-in prompt".into())),
    };
    if !cancelled.load(Ordering::Relaxed) {
        show(&prompt);
    }

    let deadline = Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let stopped = cancelled.load(Ordering::Relaxed);
        if stopped || remaining.is_zero() {
            let _ = server.request(
                "account/login/cancel",
                json!({ "loginId": login_id }),
                SHORT,
            );
            return Err(if stopped {
                LoginError::Cancelled
            } else {
                LoginError::TimedOut(timeout.as_secs() / 60)
            });
        }
        match server.next_message(remaining.min(Duration::from_secs(1)))? {
            Some(Message::Notification { method, params })
                if method == "account/login/completed" =>
            {
                let id = params.get("loginId").and_then(Value::as_str);
                if id != Some(login_id.as_str()) {
                    continue;
                }
                if params.get("success").and_then(Value::as_bool) == Some(true) {
                    authorized();
                    let signed_in = account(server)?;
                    if !signed_in.is_chatgpt() {
                        return Err(LoginError::Failed(
                            "Codex did not confirm a ChatGPT account".into(),
                        ));
                    }
                    return Ok(signed_in);
                }
                let error = params
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown reason");
                let error = match &prompt {
                    LoginPrompt::Browser { url } => error.replace(url, "[redacted]"),
                    LoginPrompt::DeviceCode { url, code } => {
                        error.replace(url, "[redacted]").replace(code, "[redacted]")
                    }
                };
                return Err(LoginError::Failed(error));
            }
            Some(Message::Request { id, method, .. }) => {
                server.respond_error(
                    &id,
                    -32601,
                    &format!("{method} not handled during sign-in"),
                )?;
            }
            _ => {}
        }
    }
}

/// Signs out the account managed by this app-server.
pub fn logout(server: &mut AppServer) -> Result<(), ClientError> {
    server.request("account/logout", json!({}), SHORT)?;
    Ok(())
}

/// Raw `account/rateLimits/read` result: subscription windows and their use.
pub fn rate_limits(server: &mut AppServer) -> Result<Value, ClientError> {
    server.request("account/rateLimits/read", json!({}), SHORT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(payload: &str) -> String {
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut text = String::new();
        for chunk in payload.as_bytes().chunks(3) {
            let block =
                chunk.iter().fold(0u32, |a, b| (a << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
            for i in 0..=chunk.len() {
                text.push(TABLE[(block >> (18 - 6 * i) & 63) as usize] as char);
            }
        }
        format!("e30.{text}.signature")
    }

    #[test]
    fn the_expiry_of_a_token_is_read_from_its_claims() {
        assert_eq!(
            jwt_claims(&jwt(r#"{"exp":1800000000,"sub":"é"}"#)),
            Some(json!({ "exp": 1_800_000_000, "sub": "é" }))
        );
        assert_eq!(jwt_claims("not-a-jwt"), None);
        let login = |exp: i64| CliLogin {
            access_token: jwt(&format!(r#"{{"exp":{exp}}}"#)),
            account_id: "a".into(),
        };
        assert!(login(1).expires_within(Duration::ZERO));
        assert!(!login(9_999_999_999).expires_within(Duration::from_secs(300)));
        assert_eq!(login(1).expiry(), Some(1));
    }

    #[test]
    fn a_token_names_its_account_whole_or_not_at_all() {
        let owner = |auth: &str| {
            let claims = format!(r#"{{"https://api.openai.com/auth":{auth}}}"#);
            let login = CliLogin {
                access_token: jwt(&claims),
                account_id: "workspace".into(),
            };
            login.owner().map(|owner| (owner.account, owner.group))
        };
        let whole = Some(("workspace".to_owned(), "person".to_owned()));
        let named = r#"{"chatgpt_account_id":"workspace","chatgpt_user_id":"person"}"#;
        assert_eq!(owner(named), whole);
        let earlier = r#"{"chatgpt_account_id":"workspace","user_id":"person"}"#;
        assert_eq!(owner(earlier), whole);
        for partial in [
            "{}",
            r#"{"chatgpt_account_id":"workspace"}"#,
            r#"{"chatgpt_account_id":"workspace","chatgpt_user_id":""}"#,
            r#"{"chatgpt_user_id":"person"}"#,
            // Not the account the CLI signed in with.
            r#"{"chatgpt_account_id":"another","chatgpt_user_id":"person"}"#,
        ] {
            assert_eq!(owner(partial), None, "{partial}");
        }
    }

    #[test]
    fn only_a_chatgpt_login_is_borrowed_and_never_its_refresh_token() {
        let dir = tempfile::tempdir().unwrap();
        assert!(read_cli_login(dir.path()).is_none());
        let write = |text: &str| std::fs::write(dir.path().join("auth.json"), text).unwrap();
        write(r#"{"auth_mode":"apikey","OPENAI_API_KEY":"k"}"#);
        assert!(read_cli_login(dir.path()).is_none());
        write(
            r#"{"auth_mode":"chatgpt","tokens":{"access_token":"a","refresh_token":"secret","account_id":"c"}}"#,
        );
        let login = read_cli_login(dir.path()).unwrap();
        assert_eq!(login.account_id, "c");
        assert!(!login.refreshed().to_string().contains("secret"));
    }
}
