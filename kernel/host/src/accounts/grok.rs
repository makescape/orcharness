//! Grok subscription credentials. Only the access token leaves this module.
//! The managed device flow follows the public xAI integration in Hermes Agent (MIT):
//! https://github.com/NousResearch/hermes-agent/blob/main/hermes_cli/auth_xai.py

mod book;
mod catalog;
mod oidc;
mod proxy;
mod quota;
mod storage;

pub(crate) use book::book;
pub(crate) use catalog::{model_options, model_windows, ModelOptions};

use super::{AccountView, Login};
use crate::engines::AccountId;
use chrono::{DateTime, Utc};
use orcharness_kernel_core::engine_env::SecretValue;
use std::path::Path;

/// The official CLI whose proxy headers Kernel sends.
pub(crate) const CLI_VERSION: &str = "1.0.106";
const PROVIDER: &str = "grok";
const BORROWED: &str = "Use the official Grok CLI to manage its borrowed login.";
const SIGN_IN: &str = "Sign in to this Grok account to continue.";
const CANCELLED: &str = "Grok sign-in was cancelled.";

struct Credentials {
    access: SecretValue,
    refresh: SecretValue,
    issued: DateTime<Utc>,
    expires: DateTime<Utc>,
}

impl Credentials {
    fn expiring(&self, now: DateTime<Utc>) -> bool {
        let lifetime = (self.expires - self.issued).num_seconds();
        let limit = if lifetime <= 45 * 60 { 120 } else { 3600 };
        (self.expires - now).num_seconds() <= limit.min(lifetime.max(0) / 3)
    }
}

enum Stored {
    Credentials(Credentials),
    SignInRequired,
}

/// The login alone, from this machine's files: what a session or a model list checks.
pub(crate) fn account(data_dir: &Path, account: &AccountId) -> AccountView {
    let connected = if account.is_cli() {
        borrowed().map(|value| value.is_some_and(|(_, expires)| expires > Utc::now()))
    } else {
        book::require(data_dir, account)
            .and_then(|()| storage::managed(data_dir, account).read())
            .and_then(|value| match value {
                Some(Stored::Credentials(_)) => Ok(true),
                Some(Stored::SignInRequired) => Err(SIGN_IN.into()),
                None => Ok(false),
            })
    };
    AccountView {
        account: Some(account.to_string()),
        connected: matches!(connected, Ok(true)),
        borrowed: account.is_cli(),
        error: connected.err(),
        ..AccountView::failed(PROVIDER, String::new())
    }
}

/// The login and its plan's usage limit, asked of xAI: what a client shows of the account.
/// A limit that cannot be read leaves the account connected and says why.
pub(crate) fn account_with_quota(data_dir: &Path, account: &AccountId) -> AccountView {
    quota_view(data_dir, account, proxy::Client::production())
}

fn quota_view(
    data_dir: &Path,
    account: &AccountId,
    client: Result<proxy::Client, proxy::Failure>,
) -> AccountView {
    let view = self::account(data_dir, account);
    if !view.connected {
        return view;
    }
    let read = client
        .and_then(|client| client.read(data_dir, account, quota::PATH, "usage limit"))
        .map_err(proxy::Failure::text)
        .and_then(|body| quota::windows(&body));
    match read {
        Ok(windows) => AccountView {
            windows,
            observed_at_ms: Some(super::now_ms()),
            live: true,
            ..view
        },
        Err(error) => AccountView {
            error: Some(error),
            // Renewing the login may have ended it.
            ..self::account(data_dir, account)
        },
    }
}

pub(crate) fn login(data_dir: &Path, account: &AccountId, login: &Login) -> Result<(), String> {
    if account.is_cli() {
        return Err(BORROWED.into());
    }
    book::require(data_dir, account)?;
    sign_in(data_dir, account, login, &oidc::Client::production()?)
}

fn sign_in(
    data_dir: &Path,
    account: &AccountId,
    login: &Login,
    client: &oidc::Client,
) -> Result<(), String> {
    let result = client.device_login(login).and_then(|credentials| {
        let store = storage::managed(data_dir, account);
        let _held = store.lock(Some(login))?;
        book::require(data_dir, account)?;
        if login.is_cancelled() {
            return Err(CANCELLED.into());
        }
        store.save(&Stored::Credentials(credentials))
    });
    login.clear_prompt();
    result
}

pub(crate) fn logout(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    if account.is_cli() {
        return Err(BORROWED.into());
    }
    book::require(data_dir, account)?;
    let store = storage::managed(data_dir, account);
    let Some(_held) = store.lock_existing()? else {
        return Ok(());
    };
    book::require(data_dir, account)?;
    store.clear()
}

pub(crate) fn access(
    data_dir: &Path,
    account: &AccountId,
    rejected: Option<&SecretValue>,
) -> Result<SecretValue, String> {
    if account.is_cli() {
        // The CLI is the only writer of this credential and its refresh lease.
        return borrowed()?
            .filter(|(value, expires)| *expires > Utc::now() && rejected != Some(value))
            .map(|(value, _)| value)
            .ok_or_else(|| BORROWED.into());
    }
    managed_access(data_dir, account, rejected, |refresh| {
        oidc::Client::production()
            .map_err(oidc::Failure::Other)?
            .refresh(refresh)
    })
}

fn managed_access(
    data_dir: &Path,
    account: &AccountId,
    rejected: Option<&SecretValue>,
    refresh: impl FnOnce(&SecretValue) -> Result<Credentials, oidc::Failure>,
) -> Result<SecretValue, String> {
    let store = storage::managed(data_dir, account);
    let Some(_held) = store.lock_existing()? else {
        return Err(SIGN_IN.into());
    };
    book::require(data_dir, account)?;
    // Read after acquiring the lock: a second process may have replaced the rejected token.
    let Some(Stored::Credentials(current)) = store.read()? else {
        return Err(SIGN_IN.into());
    };
    let now = Utc::now();
    if let Some(rejected) = rejected {
        if *rejected != current.access {
            return (current.expires > now)
                .then_some(current.access)
                .ok_or_else(|| SIGN_IN.into());
        }
    } else if !current.expiring(now) {
        return Ok(current.access);
    }

    match refresh(&current.refresh) {
        Ok(fresh) => {
            let returned = fresh.access.clone();
            store.save(&Stored::Credentials(fresh))?;
            Ok(returned)
        }
        Err(oidc::Failure::InvalidGrant) => {
            store.save(&Stored::SignInRequired)?;
            Err(SIGN_IN.into())
        }
        Err(oidc::Failure::Other(error)) => Err(error),
    }
}

fn borrowed() -> Result<Option<(SecretValue, DateTime<Utc>)>, String> {
    let Some(home) = orcharness_kernel_platform::home_dir() else {
        return Ok(None);
    };
    storage::read_cli(&home)
}

fn bearer(value: &str) -> bool {
    !value.starts_with("xai-") && credential_chars(value)
}

fn credential_chars(value: &str) -> bool {
    (8..=64 * 1024).contains(&value.len())
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'-' | b'.' | b'_' | b'~' | b'+' | b'/' | b'=')
        })
}

#[cfg(test)]
mod tests;
