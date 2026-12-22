//! Sign-in delegated to `claude auth` in the isolated `CLAUDE_CONFIG_DIR`:
//! Claude Code runs the OAuth flow and keeps the tokens (macOS keychain):
//! orcharness never reads them (the CLI's access token aside: [`crate::accounts`]).
//! Quotas come from `engine::probe`.
use super::ClaudeConfig;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// How long a window-driven sign-in may wait for the browser.
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Account metadata from Claude Code's JSON status command.
#[derive(Debug, Clone, Default)]
pub struct Status {
    /// Whether Claude Code reports an authenticated account.
    pub logged_in: bool,
    /// `claude.ai`, `console`, `none`… as reported by Claude Code.
    pub auth_method: Option<String>,
    /// Account address reported by Claude Code, when present.
    pub email: Option<String>,
    /// Plan or subscription type reported by Claude Code.
    pub subscription: Option<String>,
    /// The organization of the subscription (`orgName`, else `orgId`): one address
    /// can belong to a personal plan and to a team.
    pub organization: Option<String>,
    /// Stable account identifier when the CLI provides it.
    pub account_id: Option<String>,
    /// Stable organization identifier when the CLI provides it.
    pub organization_id: Option<String>,
    /// Configuration directory reported by Claude Code, if present.
    pub config_dir: Option<String>,
}

impl Status {
    /// A local binding for the CLI subscription, without recording its address or organization.
    pub(crate) fn session_identity(&self) -> Option<String> {
        use sha2::{Digest, Sha256};

        if !self.logged_in {
            return None;
        }
        let email = self
            .email
            .as_deref()
            .map(|email| email.trim().to_lowercase());
        let identity = self
            .account_id
            .as_deref()
            .or(email.as_deref())
            .filter(|id| !id.is_empty())?;
        let organization = self
            .organization_id
            .as_deref()
            .or(self.organization.as_deref());
        let account =
            serde_json::json!([identity, organization, self.subscription, self.auth_method]);
        Some(format!(
            "{:x}",
            Sha256::digest(account.to_string().as_bytes())
        ))
    }
}

/// `claude --version`; `AuthError::Spawn` when Claude Code is not there.
pub fn installed_version(config: &ClaudeConfig) -> Result<Option<String>, AuthError> {
    let mut command = config.base_command().map_err(AuthError::Spawn)?;
    command.arg("--version");
    let stdout = run(&mut command, "--version", config.request_timeout)?;
    Ok(stdout.split_whitespace().next().map(str::to_owned))
}

/// Failure to launch or complete a Claude Code authentication command.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error(
        "claude not found or not executable ({0}): install Claude Code or set ORCHARNESS_KERNEL_CLAUDE"
    )]
    /// The configured Claude Code command could not be started.
    Spawn(std::io::Error),
    /// The authentication command reached its deadline.
    #[error("claude auth {command}: timed out after {seconds} s")]
    Timeout {
        /// Authentication subcommand being executed.
        command: String,
        /// Time allowed for the command, in seconds.
        seconds: u64,
    },
    /// Claude Code reported a failure or returned a malformed reply.
    #[error("claude auth {command}: {detail}")]
    Failed {
        /// Authentication subcommand that failed.
        command: String,
        /// Diagnostic from the command or its response decoder.
        detail: String,
    },
    /// The user cancelled the pending sign-in.
    #[error("Claude sign-in cancelled")]
    Cancelled,
    #[error(
        "the CLI account signs in and out in a terminal (`claude auth login`), not from orcharness"
    )]
    /// The account is borrowed from the CLI, which owns its sign-in and sign-out.
    Borrowed,
}

fn text(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| value.get(*k).and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Decodes account metadata from the CLI status object, accepting its nested and flat forms.
pub fn parse_status(value: &Value) -> Status {
    let account = value.get("account").unwrap_or(value);
    Status {
        logged_in: value.get("loggedIn").and_then(Value::as_bool) == Some(true),
        auth_method: text(value, &["authMethod"]),
        email: text(account, &["email", "emailAddress"]),
        subscription: text(account, &["subscriptionType", "subscription", "plan"]),
        organization: text(
            account,
            &["orgName", "organizationName", "orgId", "organizationId"],
        )
        .or_else(|| {
            text(
                value,
                &["orgName", "organizationName", "orgId", "organizationId"],
            )
        }),
        account_id: text(account, &["accountUuid", "accountId"]),
        organization_id: text(account, &["orgId", "organizationId"])
            .or_else(|| text(value, &["orgId", "organizationId"])),
        config_dir: text(value, &["configDirectory"]),
    }
}

/// Its error says what Claude Code wrote last on stderr, short, redacted, and without the
/// secrets of its environment.
fn run(command: &mut Command, name: &str, timeout: Duration) -> Result<String, AuthError> {
    let secrets = crate::secret_values(command);
    // A descendant can inherit the handles after Claude itself exits. Read a
    // snapshot of each file without waiting for the descendant to close it.
    let stdout = tempfile::NamedTempFile::new().map_err(AuthError::Spawn)?;
    let stderr = tempfile::NamedTempFile::new().map_err(AuthError::Spawn)?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout.reopen().map_err(AuthError::Spawn)?)
        .stderr(stderr.reopen().map_err(AuthError::Spawn)?)
        .spawn()
        .map_err(AuthError::Spawn)?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(AuthError::Spawn)? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AuthError::Timeout {
                command: name.into(),
                seconds: timeout.as_secs(),
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let snapshot = |file: &std::fs::File| -> Result<Vec<u8>, AuthError> {
        let size = file.metadata().map_err(AuthError::Spawn)?.len();
        let mut bytes = Vec::new();
        file.take(size)
            .read_to_end(&mut bytes)
            .map_err(AuthError::Spawn)?;
        Ok(bytes)
    };
    let stdout = String::from_utf8_lossy(&snapshot(stdout.as_file())?).into_owned();
    if !status.success() && stdout.trim().is_empty() {
        return Err(AuthError::Failed {
            command: name.into(),
            detail: orcharness_kernel_core::engine_exit::masked_tail(
                &String::from_utf8_lossy(&snapshot(stderr.as_file())?),
                &secrets.iter().map(|s| s.expose()).collect::<Vec<_>>(),
            ),
        });
    }
    Ok(stdout)
}

/// Runs the selected account's `claude auth status --json` command.
pub fn status(config: &ClaudeConfig) -> Result<Status, AuthError> {
    let mut command = config.base_command().map_err(AuthError::Spawn)?;
    command.args(["auth", "status", "--json"]);
    let stdout = run(&mut command, "status", config.request_timeout)?;
    let value: Value = serde_json::from_str(stdout.trim()).map_err(|e| AuthError::Failed {
        command: "status".into(),
        detail: format!("unreadable answer ({e})"),
    })?;
    Ok(parse_status(&value))
}

/// The CLI's login as the CLI's own Claude Code says, in its own configuration, outside
/// the sandbox: `--json` reads it and renews nothing.
pub fn cli_status(config: &ClaudeConfig) -> Result<Status, AuthError> {
    status(&config.on_the_host())
}

/// Asks the CLI's own Claude Code, on the host and in its own configuration, to renew
/// its login: `claude auth status --text` renews a token within 5 minutes of its expiry
/// without a model call (measured with 2.1.334; `--json` renews nothing). A single-use
/// refresh token must have a single user: orcharness never renews it itself.
pub(crate) fn renew_cli_login(config: &ClaudeConfig) -> Result<(), AuthError> {
    let mut command = config
        .on_the_host()
        .base_command()
        .map_err(AuthError::Spawn)?;
    // Decided on its exit status alone: nothing it writes is read, so nothing of it (the
    // renewed token is in no environment to mask) can reach an error or a log.
    let mut child = command
        .args(["auth", "status", "--text"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(AuthError::Spawn)?;
    let deadline = Instant::now() + config.request_timeout;
    let exit = loop {
        if let Some(exit) = child.try_wait().map_err(AuthError::Spawn)? {
            break exit;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AuthError::Timeout {
                command: "status".into(),
                seconds: config.request_timeout.as_secs(),
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if exit.success() {
        Ok(())
    } else {
        Err(AuthError::Failed {
            command: "status".into(),
            detail: format!("Claude Code did not renew the sign-in ({exit})"),
        })
    }
}

/// Interactive: Claude Code opens the browser and may ask for a code in the
/// terminal, so stdio is inherited. `console` bills the Anthropic Console
/// (API) instead of the Claude subscription. The caller reads the status after it.
pub fn login(config: &ClaudeConfig, console: bool) -> Result<(), AuthError> {
    if config.account.is_cli() {
        return Err(AuthError::Borrowed);
    }
    let mut command = config.base_command().map_err(AuthError::Spawn)?;
    command
        .args(["auth", "login"])
        .arg(if console { "--console" } else { "--claudeai" });
    let exit = command.status().map_err(AuthError::Spawn)?;
    if !exit.success() {
        return Err(AuthError::Failed {
            command: "login".into(),
            detail: format!("exit {exit}"),
        });
    }
    Ok(())
}

/// The sign-in URL in a line of `claude auth login`, if any.
fn sign_in_url(line: &str) -> Option<&str> {
    let start = line.find("https://")?;
    line[start..].split_whitespace().next()
}

/// Sign-in without a terminal, for the desktop window. Claude Code opens the
/// browser itself; `on_url` gets the link it prints for when it could not, and
/// `codes` carries the code that link's page shows, typed in the window.
pub fn login_detached(
    config: &ClaudeConfig,
    timeout: Duration,
    cancelled: &AtomicBool,
    codes: &Receiver<String>,
    on_url: impl Fn(&str) + Send + 'static,
) -> Result<Status, AuthError> {
    login_detached_as(config, None, timeout, cancelled, codes, on_url)
}

/// Same, with the sign-in page filled in with `email` (`--email`), for an account
/// added beside others. The address only prefills the page: Claude decides.
pub fn login_detached_as(
    config: &ClaudeConfig,
    email: Option<&str>,
    timeout: Duration,
    cancelled: &AtomicBool,
    codes: &Receiver<String>,
    on_url: impl Fn(&str) + Send + 'static,
) -> Result<Status, AuthError> {
    if config.account.is_cli() {
        return Err(AuthError::Borrowed);
    }
    let mut command = config.base_command().map_err(AuthError::Spawn)?;
    command.args(["auth", "login", "--claudeai"]);
    if let Some(email) = email {
        command.arg("--email").arg(email);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(AuthError::Spawn)?;
    let mut stdin = child.stdin.take();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(url) = sign_in_url(&line) {
                    on_url(url);
                }
            }
        });
    }
    let stderr = child.stderr.take().map(|mut stderr| {
        std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        })
    });
    let deadline = Instant::now() + timeout;
    let exit = loop {
        if let Some(exit) = child.try_wait().map_err(AuthError::Spawn)? {
            break exit;
        }
        let stop = if cancelled.load(Ordering::Relaxed) {
            Some(AuthError::Cancelled)
        } else if Instant::now() >= deadline {
            Some(AuthError::Timeout {
                command: "login".into(),
                seconds: timeout.as_secs(),
            })
        } else {
            None
        };
        if let Some(error) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let (Ok(code), Some(pipe)) = (codes.try_recv(), stdin.as_mut()) {
            let _ = writeln!(pipe, "{code}").and_then(|()| pipe.flush());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !exit.success() {
        let detail = stderr
            .and_then(|reader| reader.join().ok())
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| format!("exit {exit}"));
        return Err(AuthError::Failed {
            command: "login".into(),
            detail,
        });
    }
    status(config)
}

/// Signs out the selected managed account through Claude Code.
pub fn logout(config: &ClaudeConfig) -> Result<(), AuthError> {
    if config.account.is_cli() {
        return Err(AuthError::Borrowed);
    }
    let mut command = config.base_command().map_err(AuthError::Spawn)?;
    command.args(["auth", "logout"]);
    run(&mut command, "logout", config.request_timeout).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[cfg(unix)]
    #[test]
    fn auth_does_not_wait_for_descendants_to_close_output() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 3 & printf 'status'"]);
        let started = Instant::now();
        assert_eq!(
            run(&mut command, "status", Duration::from_secs(1)).unwrap(),
            "status"
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_missing_claude_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec![dir.path().join("nope").into()];
        assert!(matches!(
            installed_version(&config),
            Err(AuthError::Spawn(_))
        ));
    }

    #[test]
    fn claude_code_gets_its_directory_and_never_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let config = ClaudeConfig::isolated(dir.path());
        std::fs::create_dir_all(&config.config_dir).unwrap();
        std::fs::write(
            config.config_dir.join(".credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"a"}}"#,
        )
        .unwrap();
        let command = config.base_command().unwrap();
        let set = |name: &str| {
            command
                .get_envs()
                .any(|(key, value)| key == name && value.is_some())
        };
        assert!(set("CLAUDE_CONFIG_DIR"));
        assert!(!set("CLAUDE_CODE_OAUTH_TOKEN"));
    }

    #[test]
    fn the_sign_in_link_is_found_in_the_login_output() {
        assert_eq!(
            sign_in_url("If the browser didn't open, visit: https://claude.com/a?b=c"),
            Some("https://claude.com/a?b=c")
        );
        assert_eq!(sign_in_url("Opening browser to sign in…"), None);
        // 2.1.332 prints a short link alone on the line after "visit:".
        assert_eq!(sign_in_url("If the browser didn't open, visit:"), None);
        assert_eq!(
            sign_in_url("https://claude.ai/oauth/authorize?z-abc_DEF-123"),
            Some("https://claude.ai/oauth/authorize?z-abc_DEF-123")
        );
    }

    #[test]
    fn status_is_read_from_claude_auth_json() {
        let out = parse_status(&json!({
            "loggedIn": false, "authMethod": "none", "configDirectory": "/x/claude-home"
        }));
        assert!(!out.logged_in && out.email.is_none());
        assert_eq!(out.config_dir.as_deref(), Some("/x/claude-home"));
        let in_ = parse_status(&json!({
            "loggedIn": true, "authMethod": "claude.ai", "email": "a@b.c", "subscriptionType": "max"
        }));
        assert!(in_.logged_in);
        assert_eq!(
            (in_.email.as_deref(), in_.subscription.as_deref()),
            (Some("a@b.c"), Some("max"))
        );
    }
}
