//! Accounts of the engines and their quota windows, read the way the
//! harness CLI does (`orcharness-kernel status`), never their secrets.
//!
//! ChatGPT: `codex app-server` reports the account and its rate limits.
//! Claude: Claude Code reports each account; its quota windows are read from
//! the endpoint behind `/usage` with that account's token, or failing that from
//! the rate-limit events of past turns on that account in the journal, with the
//! time they were observed. The CLI's login has only the journal: its token is
//! the CLI's secret.
//! Grok: its program says who is signed in and where the plan's usage limit stands.
//! An ACP agent with a setup (OpenCode): its program and its providers' connections.
mod agent;
mod chatgpt;
mod claude;
pub(crate) mod grok;
mod login;
mod runtime;
mod windows;

pub use agent::agent;
pub use chatgpt::{chatgpt, login_chatgpt, logout_chatgpt};
pub use claude::{claude, login_claude, logout_claude};
pub use login::{DeviceCode, Login, LoginEnd};
pub use runtime::RuntimeView;
pub use windows::{claude_usage_windows, claude_windows, codex_windows, UsageWindow};

use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
/// Account status, usage and runtime details exposed to a client.
pub struct AccountView {
    /// Stable ID of the account provider.
    pub provider: &'static str,
    /// The account read (Claude, ChatGPT); absent for an ACP agent, which has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// Whether the selected account has a usable login as far as the provider reports.
    pub connected: bool,
    /// Email reported by the provider, if available.
    pub email: Option<String>,
    /// As Claude Code names it: two accounts of the same address and
    /// organization are the same subscription.
    pub organization: Option<String>,
    /// Subscription or usage plan reported by the provider.
    pub plan: Option<String>,
    /// Known usage windows for this account.
    pub windows: Vec<UsageWindow>,
    /// When the windows were read.
    pub observed_at_ms: Option<i64>,
    /// Read from the provider just now, not from the last turn of the journal.
    pub live: bool,
    /// Diagnostic when the account could not be read.
    pub error: Option<String>,
    /// The login is the CLI's (Codex, or Claude Code's own): orcharness uses it and
    /// cannot sign it out.
    pub borrowed: bool,
    /// Program discovery and compatibility information for this provider.
    pub runtime: RuntimeView,
    /// The providers an ACP agent is connected to (OpenCode), none for Codex and Claude.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub connections: Option<Vec<orcharness_kernel_engine_acp::setup::AuthProvider>>,
    /// The providers declared in an ACP agent's own configuration, which it reaches
    /// without a connection (a local model), and that file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured: Option<ConfiguredView>,
    /// One line on what an instance billed to the API used, from its provider (OpenRouter:
    /// spent, and what its limit leaves); absent for the others.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The engine's own sign-in to this signed-out account, to run in a terminal of the
    /// machine when no browser answers there (Claude): what its page asks to paste is then
    /// typed in the engine's program, never in a window.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sign_in_command: Option<String>,
}

pub use orcharness_rpc::accounts::ConfiguredView;

impl AccountView {
    pub(crate) fn failed(provider: &'static str, error: String) -> Self {
        Self {
            provider,
            account: None,
            connected: false,
            email: None,
            organization: None,
            plan: None,
            windows: Vec::new(),
            observed_at_ms: None,
            live: false,
            error: Some(error),
            borrowed: false,
            runtime: RuntimeView::found(None, ""),
            connections: None,
            configured: None,
            note: None,
            sign_in_command: None,
        }
    }
}

/// What an instance billed to the API (`providers`) shows in place of an account: its
/// key is in the vault, it has no subscription, so no quota windows. Nothing of the key.
pub fn api_key(
    provider: &'static str,
    instance: &str,
    program: Option<&crate::programs::Choice>,
) -> AccountView {
    AccountView {
        provider,
        account: Some(instance.to_owned()),
        connected: true,
        plan: Some(API_KEY_PLAN.to_owned()),
        error: None,
        runtime: program.map_or_else(|| RuntimeView::found(None, ""), RuntimeView::chosen),
        ..AccountView::failed(provider, String::new())
    }
}

/// Who `account` of `provider` is signed in as now, read from its engine (Claude Code's
/// `auth status`, Codex's app-server): at the end of a sign-in, never in a listing.
/// `None` when signed out or unreadable.
pub fn signed_in_as(
    provider: &str,
    data_dir: &std::path::Path,
    account: &orcharness_kernel_engine_claude::accounts::AccountId,
) -> Option<crate::providers::Identity> {
    match provider {
        "chatgpt" => {
            let view = chatgpt(data_dir, account);
            view.connected
                .then(|| crate::providers::Identity::of(view.email.as_deref(), None))
                .flatten()
        }
        "claude" => {
            let config =
                orcharness_kernel_engine_claude::ClaudeConfig::for_account(data_dir, account);
            let status = orcharness_kernel_engine_claude::auth::status(&config).ok()?;
            status.logged_in.then(|| {
                crate::providers::Identity::of(
                    status.email.as_deref(),
                    status.organization.as_deref(),
                )
            })?
        }
        "grok" => grok::signed_in_as(data_dir, account),
        _ => None,
    }
}

/// The plan of an instance billed to the API, as its account view says it.
pub const API_KEY_PLAN: &str = "Billed to the API, no subscription quotas";

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}
