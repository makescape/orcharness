//! Claude: Claude Code reports each account and its quotas; the journal keeps
//! the last ones observed.
use super::{
    claude_usage_windows, claude_windows, now_ms, AccountView, Login, LoginEnd, RuntimeView,
};
use orcharness_kernel_engine_claude::accounts::AccountId;
use orcharness_kernel_engine_claude::{ClaudeConfig, CLAUDE_VERSION};
use orcharness_kernel_store::journal::Journal;
use std::path::Path;

/// The account and its quotas as Claude Code answers them on its control channel,
/// in its working folder. A failure leaves the windows of the journal.
fn claude_probe(
    mut config: ClaudeConfig,
) -> Result<orcharness_kernel_engine_claude::engine::AccountProbe, String> {
    config.mode = orcharness_kernel_engine_claude::Mode::Orcharness;
    let cwd = config.work_dir.clone();
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    orcharness_kernel_engine_claude::engine::probe(config, &cwd).map_err(|e| e.to_string())
}

/// Same sign-in as `orcharness-kernel login --engine claude --account`, without a
/// terminal. `email` prefills Claude's page, for an account added beside others.
pub fn login_claude(
    data_dir: &Path,
    account: &AccountId,
    email: Option<&str>,
    login: &Login,
    on_url: impl Fn(&str) + Send + 'static,
) -> Result<LoginEnd, String> {
    use orcharness_kernel_engine_claude::auth::{login_detached, status, AuthError, LOGIN_TIMEOUT};
    orcharness_kernel_engine_claude::accounts::require(data_dir, account)
        .map_err(|e| e.to_string())?;
    let config = ClaudeConfig::for_account(data_dir, account);
    if status(&config).map_err(|e| e.to_string())?.logged_in {
        return Ok(LoginEnd::Connected);
    }
    let done = match login_detached(&config, email, LOGIN_TIMEOUT, &login.cancelled, on_url) {
        Err(AuthError::Cancelled) => return Ok(LoginEnd::Cancelled),
        done => done.map_err(|e| e.to_string())?,
    };
    if done.logged_in {
        Ok(LoginEnd::Connected)
    } else {
        Err("claude auth login ended without a signed-in account".into())
    }
}

/// Signs out of the selected orcharness-managed Claude account.
pub fn logout_claude(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    orcharness_kernel_engine_claude::accounts::require(data_dir, account)
        .map_err(|e| e.to_string())?;
    orcharness_kernel_engine_claude::auth::logout(&ClaudeConfig::for_account(data_dir, account))
        .map_err(|e| e.to_string())
}

/// Reads the selected Claude login and its latest known usage windows.
pub fn claude(data_dir: &Path, journal: &Journal, account: &AccountId) -> AccountView {
    use orcharness_kernel_engine_claude::auth::{installed_version, AuthError};
    let named = |view: AccountView| AccountView {
        account: Some(account.to_string()),
        borrowed: account.is_cli(),
        ..view
    };
    if let Err(e) = orcharness_kernel_engine_claude::accounts::require(data_dir, account) {
        return named(AccountView::failed("claude", e.to_string()));
    }
    let mut config = ClaudeConfig::for_account(data_dir, account);
    let mut version = installed_version(&config);
    if matches!(version, Err(AuthError::Spawn(_))) {
        // Installed since the login shell's PATH was read: « Vérifier à nouveau » finds it.
        orcharness_kernel_platform::shell_path::refresh_login_path();
        config = ClaudeConfig::for_account(data_dir, account);
        version = installed_version(&config);
    }
    let runtime = match version {
        Ok(found) => RuntimeView::any_version(found),
        Err(AuthError::Spawn(_)) => {
            return named(AccountView {
                error: None,
                runtime: RuntimeView::missing(CLAUDE_VERSION).with_claude_command(),
                ..AccountView::failed("claude", String::new())
            })
        }
        Err(_) => RuntimeView::any_version(None),
    };
    let sign_in_command = orcharness_kernel_engine_claude::accounts::terminal_sign_in(&config);
    let failed = |error: String| {
        named(AccountView {
            runtime: runtime.clone(),
            sign_in_command: sign_in_command.clone(),
            ..AccountView::failed("claude", error)
        })
    };
    let status = match orcharness_kernel_engine_claude::auth::status(&config) {
        Ok(status) => status,
        Err(e) => return failed(e.to_string()),
    };
    if !status.logged_in {
        return AccountView {
            error: None,
            ..failed(String::new())
        };
    }
    // Claude Code tells its quotas itself (`get_usage`): orcharness reads no token.
    let probe = claude_probe(config);
    let (email, organization, subscription) = match &probe {
        Ok(probe) => (
            probe.email.clone(),
            probe.organization.clone(),
            probe.subscription.clone(),
        ),
        Err(_) => (None, None, None),
    };
    let live = probe.and_then(|probe| {
        probe
            .rate_limits
            .map(|limits| claude_usage_windows(&limits))
            .ok_or_else(|| "Claude Code does not give the quotas of this account".to_owned())
    });
    let (windows, observed_at_ms, error) = match live {
        Ok(windows) if !windows.is_empty() => (windows, Some(now_ms()), None),
        live => {
            let reason = live.err();
            // Several accounts share the journal: read further back than for one.
            match journal.latest_of_kind("engine.claude.rate_limit", 200) {
                Ok(events) => {
                    let (windows, observed) = claude_windows(&events, account, now_ms());
                    (windows, observed, reason)
                }
                Err(e) => (Vec::new(), None, Some(e.to_string())),
            }
        }
    };
    named(AccountView {
        provider: "claude",
        account: None,
        connected: true,
        email: status.email.or(email),
        organization: status.organization.or(organization),
        plan: status.subscription.or(subscription).or(status.auth_method),
        live: error.is_none() && observed_at_ms.is_some_and(|at| now_ms() - at < 60_000),
        windows,
        observed_at_ms,
        error,
        borrowed: false,
        runtime,
        connections: None,
        configured: None,
        note: None,
        sign_in_command: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the real quota: `cargo test -p orcharness-kernel-host live_usage -- --ignored`.
    #[test]
    #[ignore = "reads the quotas of the signed-in Claude account"]
    fn live_usage_of_the_connected_account() {
        let config = ClaudeConfig::for_account(&crate::default_data_dir(), &AccountId::default());
        let probe = claude_probe(config).unwrap();
        assert!(probe.rate_limits.is_some());
    }
}
