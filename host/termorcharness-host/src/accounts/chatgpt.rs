//! ChatGPT: `codex app-server` reports each account and its rate limits, one
//! `CODEX_HOME` per account (`termorcharness_engine_codex::accounts`).
use super::{codex_windows, now_ms, AccountView, Login, RuntimeView};
use crate::engines::{codex_account_config, codex_config, AccountId, EngineChoice};
use crate::programs::Choice;
use std::path::Path;
use termorcharness_engine_codex::accounts as codex_accounts;
use termorcharness_engine_codex::auth;
use termorcharness_engine_codex::{CodexConfig, CODEX_VERSION};

/// Codex's program on this machine (`programs`), looked for again when none was found.
fn program(data_dir: &Path) -> Option<Choice> {
    EngineChoice::parse("codex")
        .ok()?
        .program_rechecked(data_dir)
}

/// Codex as termorcharness's own login of `account` runs it: the program chosen, on the
/// account's home, without the CLI's login, which termorcharness never signs in or out.
fn own(data_dir: &Path, account: &AccountId) -> Result<CodexConfig, String> {
    codex_accounts::require_own(data_dir, account.as_str()).map_err(|e| e.to_string())?;
    Ok(codex_config(data_dir, program(data_dir).as_ref())?.own_account(data_dir, account.as_str()))
}

/// Same sign-in as `termorcharness login`, outside the sandbox like the
/// account reads above: the browser hands it back on localhost.
pub fn login_chatgpt(
    data_dir: &Path,
    account: &AccountId,
    login: &Login,
    on_url: impl Fn(&str) + Send + 'static,
) -> Result<(), String> {
    let mut server = own(data_dir, account)?
        .connect()
        .map_err(|e| e.to_string())?;
    if auth::account(&mut server)
        .map_err(|e| e.to_string())?
        .is_chatgpt()
    {
        return Ok(());
    }
    auth::login_cancellable(
        &mut server,
        false,
        auth::LOGIN_TIMEOUT,
        &login.cancelled,
        |prompt| {
            if let auth::LoginPrompt::Browser { url } = prompt {
                on_url(url);
                let _ = termorcharness_platform::open_https(url);
            }
        },
    )
    .map(|_| ())
    .map_err(|e| e.to_string())
}

pub fn logout_chatgpt(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    let mut server = own(data_dir, account)?
        .connect()
        .map_err(|e| e.to_string())?;
    auth::logout(&mut server).map_err(|e| e.to_string())
}

/// One account as Codex reports it on that account's home; the default one as
/// before the accounts (`codex-home`, else the CLI's login).
pub fn chatgpt(data_dir: &Path, account: &AccountId) -> AccountView {
    let program = program(data_dir);
    let runtime = program
        .as_ref()
        .map_or_else(|| RuntimeView::missing(CODEX_VERSION), RuntimeView::chosen);
    let named = Some(account.to_string());
    let failed = |error: String| AccountView {
        account: named.clone(),
        runtime: runtime.clone(),
        ..AccountView::failed("chatgpt", error)
    };
    // None that termorcharness runs here: the card offers to install the validated version.
    if codex_config(data_dir, program.as_ref()).is_err() {
        return AccountView {
            error: None,
            ..failed(String::new())
        };
    }
    let config = match codex_account_config(data_dir, account, program.as_ref()) {
        Ok(config) => config,
        Err(e) => return failed(e),
    };
    let mut server = match config.connect() {
        Ok(server) => server,
        Err(e) => return failed(e.to_string()),
    };
    let account = match auth::account(&mut server) {
        Ok(account) => account,
        Err(e) => return failed(e.to_string()),
    };
    if !account.is_chatgpt() {
        return AccountView {
            connected: false,
            error: None,
            ..failed(String::new())
        };
    }
    let (windows, error) = match auth::rate_limits(&mut server) {
        Ok(limits) => (codex_windows(&limits), None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    AccountView {
        provider: "chatgpt",
        account: named,
        connected: true,
        email: account.email,
        organization: None,
        plan: account.plan,
        windows,
        observed_at_ms: Some(now_ms()),
        live: true,
        error,
        borrowed: server.borrows_cli_login(),
        runtime,
        connections: None,
        configured: None,
        note: None,
    }
}
