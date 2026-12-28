//! Grok subscription accounts. The official program signs each one in, keeps its login and
//! renews it, in a folder of the account's (`orcharness_kernel_engine_acp::grok`); for the login
//! of the machine's own CLI, where that CLI keeps it. No token is read here.

mod book;
mod quota;
mod storage;

pub(crate) use book::book;

use super::{AccountView, Login, RuntimeView};
use crate::engines::{acp, AccountId, EngineChoice};
use crate::programs::Choice;
use orcharness_kernel_engine_acp::grok::{self, Status};
use orcharness_kernel_engine_acp::AcpConfig;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

const PROVIDER: &str = "grok";
const BORROWED: &str = "Use the official Grok CLI to manage its borrowed login.";
const RECONNECT: &str =
    "Sign in to this Grok account again: the official Grok program now keeps its sign-in itself.";
/// xAI's page and its code last less.
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20 * 60);

/// Grok's program on this machine, looked for again when none was found.
pub(crate) fn program(data_dir: &Path) -> Option<Choice> {
    EngineChoice::parse(PROVIDER)
        .ok()?
        .program_rechecked(data_dir)
}

/// The folder of the machine's own CLI.
fn cli_home() -> Option<PathBuf> {
    let home = orcharness_kernel_platform::home_dir()?.join(".grok");
    home.canonicalize().ok()
}

/// The folder where the program runs for `account`: its home, its conversations.
fn work_dir(data_dir: &Path, account: &AccountId) -> PathBuf {
    match account.is_cli() {
        true => data_dir.join("acp/grok"),
        false => storage::managed(data_dir, account).directory.join("agent"),
    }
}

/// Where the login of `account` is, when the program keeps one.
fn login_file(data_dir: &Path, account: &AccountId) -> Option<PathBuf> {
    match account.is_cli() {
        true => grok::login_file(&cli_home()?),
        false => grok::login_file(&grok::home(&work_dir(data_dir, account))),
    }
}

/// The program on `account`, never on another one's login.
pub(crate) fn config(
    data_dir: &Path,
    account: &AccountId,
    program: Option<&Choice>,
) -> Result<AcpConfig, String> {
    book::require(data_dir, account)?;
    let mut config = acp::config(&grok::GROK, data_dir, program)?;
    config.work_dir = work_dir(data_dir, account);
    if account.is_cli() {
        let login = login_file(data_dir, account);
        config.borrowed_login = Some(login.ok_or("The Grok CLI is signed out")?);
    } else {
        storage::managed(data_dir, account).ensure()?;
    }
    Ok(config)
}

/// The `GROK_HOME` of `account`, for the harness beside this one; `None`: the CLI's login, which
/// the default account runs on while it has none of its own.
pub(crate) fn home_to_run_on(
    data_dir: &Path,
    account: &AccountId,
) -> Result<Option<PathBuf>, String> {
    let view = self::account(data_dir, account);
    if let Some(error) = view.error {
        return Err(error);
    }
    let borrows = account.is_default()
        && !view.connected
        && login_file(data_dir, &AccountId::cli()).is_some();
    let home = grok::home(&work_dir(data_dir, account));
    Ok((!account.is_cli() && !borrows).then_some(home))
}

/// The login alone, from this machine's files: what a session or a list checks. A login that
/// ended is the program's to tell ([`account_with_quota`]).
pub(crate) fn account(data_dir: &Path, account: &AccountId) -> AccountView {
    let found = book::require(data_dir, account).and_then(|()| {
        if login_file(data_dir, account).is_some() {
            return Ok(true);
        }
        // Signed in by a version that kept the tokens itself.
        match !account.is_cli() && storage::managed(data_dir, account).has_former_login()? {
            true => Err(RECONNECT.into()),
            false => Ok(false),
        }
    });
    AccountView {
        account: Some(account.to_string()),
        connected: matches!(found, Ok(true)),
        borrowed: account.is_cli(),
        error: found.err(),
        ..AccountView::failed(PROVIDER, String::new())
    }
}

/// The account as the program says it, with its plan's usage limit: what a client shows of it.
/// A limit that cannot be read leaves the account connected and says why.
pub(crate) fn account_with_quota(data_dir: &Path, account: &AccountId) -> AccountView {
    let program = program(data_dir);
    let view = AccountView {
        runtime: program.as_ref().map_or_else(
            || RuntimeView::missing(grok::GROK_VERSION),
            RuntimeView::chosen,
        ),
        ..self::account(data_dir, account)
    };
    if !view.connected || program.as_ref().is_none_or(|found| found.chosen.is_none()) {
        return view;
    }
    let read =
        config(data_dir, account, program.as_ref()).and_then(|config| grok::status(&config, true));
    match read {
        Ok(status) => of_status(view, status),
        Err(error) => AccountView {
            connected: false,
            error: Some(error),
            ..view
        },
    }
}

fn of_status(view: AccountView, status: Status) -> AccountView {
    let limits = status
        .billing
        .map(|read| read.and_then(|said| quota::windows(&said)));
    let (windows, error) = match limits {
        Some(Ok(windows)) => (windows, None),
        Some(Err(error)) => (Vec::new(), Some(error)),
        None => (Vec::new(), None),
    };
    AccountView {
        connected: status.connected,
        email: status.email,
        organization: status.organization,
        observed_at_ms: (!windows.is_empty()).then(super::now_ms),
        live: status.connected,
        windows,
        error,
        ..view
    }
}

/// Who `account` is signed in as now, asked of the program.
pub(super) fn signed_in_as(
    data_dir: &Path,
    account: &AccountId,
) -> Option<crate::providers::Identity> {
    let config = config(data_dir, account, program(data_dir).as_ref()).ok()?;
    let status = grok::status(&config, false).ok()?;
    crate::providers::Identity::of(status.email.as_deref(), status.organization.as_deref())
}

pub(crate) fn login(data_dir: &Path, account: &AccountId, login: &Login) -> Result<(), String> {
    if account.is_cli() {
        return Err(BORROWED.into());
    }
    let config = config(data_dir, account, program(data_dir).as_ref())?;
    let result = grok::login(
        &config,
        LOGIN_TIMEOUT,
        || login.is_cancelled(),
        |page| login.set_device_code(&page.url, &page.code),
    );
    login.clear_prompt();
    result?;
    storage::managed(data_dir, account).clear_former_login()
}

pub(crate) fn logout(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    if account.is_cli() {
        return Err(BORROWED.into());
    }
    book::require(data_dir, account)?;
    sign_out(data_dir, account)
}

fn sign_out(data_dir: &Path, account: &AccountId) -> Result<(), String> {
    if login_file(data_dir, account).is_some() {
        grok::logout(&config(data_dir, account, program(data_dir).as_ref())?)?;
    }
    storage::managed(data_dir, account).clear_former_login()
}

/// The context window of each model, from what the program last listed on this machine: no
/// login and no request, for the display of a past task.
pub(crate) fn model_windows(data_dir: &Path) -> BTreeMap<String, u64> {
    let own = [AccountId::cli(), AccountId::default()];
    let named = (book().folders)(data_dir).unwrap_or_default();
    let named = named
        .iter()
        .filter_map(|found| AccountId::parse(&found.id).ok());
    let homes = own.into_iter().chain(named);
    let mut homes: Vec<_> = homes
        .map(|id| grok::home(&work_dir(data_dir, &id)))
        .collect();
    homes.extend(cli_home());
    homes
        .iter()
        .rev()
        .flat_map(|home| windows_of(home))
        .collect()
}

fn windows_of(home: &Path) -> BTreeMap<String, u64> {
    let bytes = storage::read_model_cache(home).ok().flatten();
    let cache = bytes.and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let models = cache.as_ref().and_then(|cache| cache["models"].as_object());
    let window = |(id, entry): (&String, &serde_json::Value)| {
        let info = &entry["info"];
        let window = info["context_window"]
            .as_u64()
            .filter(|window| *window > 0)?;
        (info["id"] == **id).then(|| (id.clone(), window))
    };
    models.into_iter().flatten().filter_map(window).collect()
}

#[cfg(test)]
mod tests;
