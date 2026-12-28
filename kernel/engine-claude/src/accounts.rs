//! Several Claude subscriptions, one `CLAUDE_CONFIG_DIR` each: Claude Code keeps
//! one login per directory (the macOS keychain item is named after a hash of it,
//! elsewhere `.credentials.json` lies inside). orcharness only names the directories,
//! never holds a token: <https://code.claude.com/docs/en/authentication#log-in-with-multiple-accounts>.
//!
//! The account `default` is `claude-home`, as before; the others live in
//! `claude-accounts/<id>/`, with an `account.json` holding their name and creation
//! time, never a secret. The account `cli` is the login of the machine's own Claude
//! Code (`~/.claude`, the keychain item without a suffix), as T3 Code uses it: Claude Code
//! runs on it without `CLAUDE_CONFIG_DIR`, and reads it alone. orcharness never reads its
//! token, never renews it and does not sign it out. The engine sandbox of Linux and Windows
//! cannot hold that login ([`CLI_UNCONFINABLE`]): there it is refused, and an account of
//! orcharness's is signed in once. The default account falls back on that login while it has
//! none of its own and it can run here ([`ClaudeConfig::on_cli_login`]).
//! The CLI and `orcharness-kernel-host` both go through here.
use crate::auth::{self, AuthError};
use crate::ClaudeConfig;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The account every task had before there were several: `claude-home`.
pub const DEFAULT_ACCOUNT: &str = orcharness_kernel_core::engine::DEFAULT_ACCOUNT;
/// The login of the machine's own Claude Code, borrowed like Codex's `with_cli_login`.
pub const CLI_ACCOUNT: &str = "cli";
/// Folder of the other accounts, in the data directory.
pub const ACCOUNTS_DIR: &str = "claude-accounts";
/// Name and creation time of an account, beside Claude Code's own files.
const META_FILE: &str = "account.json";
const MAX_ID: usize = 40;
const MAX_LABEL: usize = 60;
/// Generated ids tried before giving up: another window may create at the same time.
const CREATE_ATTEMPTS: usize = 16;

/// Becomes a folder name: lowercase ASCII letters, digits and `-`, starting with
/// a letter or digit. Nothing that could climb out of `claude-accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct AccountId(String);

/// Invalid account metadata or an account operation that could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// The identifier failed the account directory's naming rules.
    #[error("invalid Claude account id: {0:?}")]
    InvalidId(String),
    /// The trimmed label is empty, too long or contains a control character.
    #[error("invalid account name: 1 to {MAX_LABEL} characters, no line break")]
    InvalidLabel,
    /// No managed account exists under the supplied identifier.
    #[error("Claude account \"{0}\" does not exist on this machine: pick another account in the model picker")]
    Unknown(AccountId),
    /// The default account may be signed out but keeps its directory entry.
    #[error("the main Claude account cannot be removed: it can only sign out")]
    DefaultIsPermanent,
    /// The borrowed account must be managed through Claude Code outside orcharness.
    #[error("the CLI account belongs to Claude Code: orcharness does not rename, sign out or remove it (`claude auth logout` in a terminal)")]
    Borrowed,
    /// Signing out failed, so removal leaves the account registered.
    #[error("Claude account \"{id}\": cannot sign out ({source}); the account is not removed")]
    Logout {
        /// Managed account that remains registered.
        id: AccountId,
        /// Authentication command failure that prevented removal.
        source: AuthError,
    },
    /// The account directory or its metadata could not be read or written.
    #[error("Claude account: {0}")]
    Io(#[from] std::io::Error),
}

impl AccountId {
    /// Validates an identifier before using it as a directory or account key.
    pub fn parse(value: &str) -> Result<Self, AccountError> {
        let valid = !value.is_empty()
            && value.len() <= MAX_ID
            && value
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && value
                .bytes()
                .next()
                .is_some_and(|b| b.is_ascii_alphanumeric());
        if valid {
            Ok(Self(value.to_owned()))
        } else {
            Err(AccountError::InvalidId(value.to_owned()))
        }
    }

    /// `None` is the default account: what a caller that knows of no account sends.
    pub fn parse_or_default(value: Option<&str>) -> Result<Self, AccountError> {
        value.map_or_else(|| Ok(Self::default()), Self::parse)
    }

    /// Canonical account identifier, without any display label.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether this is the permanent default managed account.
    pub fn is_default(&self) -> bool {
        self.0 == DEFAULT_ACCOUNT
    }

    /// Returns the identifier for the borrowed machine-wide Claude Code login.
    pub fn cli() -> Self {
        Self(CLI_ACCOUNT.to_owned())
    }

    /// The machine's own login: orcharness borrows it and never writes it.
    pub fn is_cli(&self) -> bool {
        self.0 == CLI_ACCOUNT
    }

    /// One of the folders of `claude-accounts`, which orcharness made and may remove.
    fn is_owned_folder(&self) -> bool {
        !self.is_default() && !self.is_cli()
    }
}

impl Default for AccountId {
    fn default() -> Self {
        Self(DEFAULT_ACCOUNT.to_owned())
    }
}

impl fmt::Display for AccountId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// `CLAUDE_CONFIG_DIR` of an account. It may not exist yet: [`exists`] says so.
pub fn account_dir(data_dir: &Path, id: &AccountId) -> PathBuf {
    if id.is_default() {
        data_dir.join("claude-home")
    } else if id.is_cli() {
        cli_home().join(".claude")
    } else {
        data_dir.join(ACCOUNTS_DIR).join(id.as_str())
    }
}

fn cli_home() -> PathBuf {
    orcharness_kernel_platform::home_dir().unwrap_or_default()
}

/// What Claude Code writes outside `~/.claude` without `CLAUDE_CONFIG_DIR`, that a
/// sandboxed engine on the CLI's login must be allowed to on macOS: `~/.claude.json`, saved
/// under the lock `~/.claude.json.lock` through a new `~/.claude.json.tmp.<pid>.<hex>`
/// (2.1.319). The profile opens it with its siblings, created later
/// (`SandboxProfile::writable_siblings`), and nothing else of the home.
pub fn cli_config_file() -> PathBuf {
    cli_home().join(".claude.json")
}

/// Whether the engine sandbox of this system keeps Claude Code from the CLI's own login:
/// nothing under the Windows profile is within an AppContainer's reach, and Landlock grants
/// a folder, not the family of names `~/.claude.json` is saved under (AGENTS.md). Handing
/// it the login's token instead would make orcharness read a Claude.ai credential, which
/// Anthropic's terms keep to Claude Code (DEV-INS-325). macOS has the keychain and the
/// Seatbelt grant of [`cli_config_file`]'s siblings.
pub const CLI_UNCONFINABLE: bool = cfg!(windows) || cfg!(target_os = "linux");

/// Why the CLI's login starts nothing under that sandbox, and the way in.
pub const CLI_UNCONFINABLE_REASON: &str =
    "the sign-in of the machine's Claude Code stays out of the engine sandbox on this system: \
     sign in once to an account of this app, or pick another account";

/// Whether the CLI's login can run a session as `config` starts it; its signed-in status
/// says the rest.
pub fn cli_login_usable(config: &ClaudeConfig) -> Result<(), String> {
    if config.cli_unconfinable() {
        return Err(CLI_UNCONFINABLE_REASON.to_owned());
    }
    Ok(())
}

/// `claude auth login` for this account, to run in a terminal of the machine when no browser
/// answers there: Claude Code then asks for the page's code itself, and nobody else sees it.
/// `None` for the CLI's own login, which needs no folder named.
pub fn terminal_sign_in(config: &ClaudeConfig) -> Option<String> {
    if config.account.is_cli() {
        return None;
    }
    let dir = config.config_dir.to_str()?;
    // Neither shell expands anything between these quotes.
    Some(if cfg!(windows) {
        format!(
            "$env:CLAUDE_CONFIG_DIR='{}'; claude auth login",
            dir.replace('\'', "''")
        )
    } else {
        format!(
            "CLAUDE_CONFIG_DIR='{}' claude auth login",
            dir.replace('\'', r"'\''")
        )
    })
}

/// The default account always exists: Claude Code creates its folder on first use.
/// The CLI's login is checked by Claude Code itself when the engine connects.
pub fn exists(data_dir: &Path, id: &AccountId) -> bool {
    id.is_default() || id.is_cli() || account_dir(data_dir, id).is_dir()
}

/// Fails with an actionable message for an account removed since it was chosen.
/// Never another account instead: a session must not change subscription silently.
pub fn require(data_dir: &Path, id: &AccountId) -> Result<(), AccountError> {
    if exists(data_dir, id) {
        Ok(())
    } else {
        Err(AccountError::Unknown(id.clone()))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Meta {
    label: String,
    created_at_ms: i64,
}

/// One account as orcharness knows it, without anything of its login.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    /// Identifier used by the session picker and account actions.
    pub id: String,
    /// `None` for the default account until it is renamed: the window names it.
    pub label: Option<String>,
    /// Creation time in Unix milliseconds, when recorded.
    pub created_at_ms: Option<i64>,
    /// `account.json` unreadable: the account still works, under its id.
    pub error: Option<String>,
    /// The CLI's login: orcharness uses it and cannot rename, sign out or remove it.
    pub borrowed: bool,
}

fn read_meta(dir: &Path) -> Result<Option<Meta>, String> {
    match std::fs::read_to_string(dir.join(META_FILE)) {
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .map_err(|e| format!("{META_FILE} unreadable ({e})")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{META_FILE} unreadable ({e})")),
    }
}

/// Written beside, then renamed: a reader never sees half of it.
fn write_meta(dir: &Path, meta: &Meta) -> std::io::Result<()> {
    let text = serde_json::to_string_pretty(meta).map_err(std::io::Error::other)?;
    let tmp = dir.join(format!("{META_FILE}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dir.join(META_FILE))
}

fn entry(id: &AccountId, dir: &Path) -> Account {
    let (meta, error) = match read_meta(dir) {
        Ok(meta) => (meta, None),
        Err(error) => (None, Some(error)),
    };
    let label = meta
        .as_ref()
        .map(|m| m.label.clone())
        .filter(|l| !l.trim().is_empty());
    Account {
        id: id.to_string(),
        // An account of the folder without a name shows its id rather than nothing.
        label: label.or_else(|| (!id.is_default()).then(|| id.to_string())),
        created_at_ms: meta.map(|m| m.created_at_ms).filter(|at| *at > 0),
        error,
        borrowed: false,
    }
}

/// The default account first, then the others by creation. A folder whose name
/// is not an id is not an account of orcharness's: it is left alone.
pub fn list(data_dir: &Path) -> Result<Vec<Account>, AccountError> {
    let default = AccountId::default();
    let mut accounts = vec![entry(&default, &account_dir(data_dir, &default))];
    let root = data_dir.join(ACCOUNTS_DIR);
    let read = match std::fs::read_dir(&root) {
        Ok(read) => read,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(accounts),
        Err(e) => return Err(e.into()),
    };
    let mut others = Vec::new();
    for item in read {
        let item = item?;
        if !item.file_type()?.is_dir() {
            continue;
        }
        let Some(id) = item
            .file_name()
            .to_str()
            .and_then(|name| AccountId::parse(name).ok())
            .filter(AccountId::is_owned_folder)
        else {
            continue;
        };
        others.push(entry(&id, &item.path()));
    }
    others.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
    accounts.extend(others);
    Ok(accounts)
}

/// The CLI's login, when the machine's Claude Code is signed in without
/// `CLAUDE_CONFIG_DIR`: `claude auth status` says so, in the CLI's own configuration.
/// Listed first by the callers. `None` when signed out, absent or unreadable.
pub fn cli_account(data_dir: &Path) -> Option<Account> {
    let config = ClaudeConfig::for_account(data_dir, &AccountId::cli());
    auth::cli_status(&config)
        .ok()
        .filter(|status| status.logged_in)
        .map(|_| Account {
            id: CLI_ACCOUNT.to_owned(),
            label: None,
            created_at_ms: None,
            error: None,
            borrowed: true,
        })
}

/// The list a window shows: the default account leaves it while it is signed out and
/// another account can run, since it is only the place a first sign-in goes (and runs on
/// the CLI's login meanwhile). Alone, or beside an account that cannot run, it stays:
/// connecting it is the way in.
/// `default_signed_in` is `None` when unknown (status unreadable, sign-in in progress):
/// the account then stays, its card says why.
pub fn shown(mut accounts: Vec<Account>, default_signed_in: Option<bool>) -> Vec<Account> {
    let usable_other = accounts
        .iter()
        .any(|a| a.id != DEFAULT_ACCOUNT && !(a.borrowed && a.error.is_some()));
    if default_signed_in == Some(false) && usable_other {
        accounts.retain(|a| a.id != DEFAULT_ACCOUNT);
    }
    accounts
}

/// Trims and validates an account's display label.
pub fn label(value: &str) -> Result<String, AccountError> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_LABEL || value.chars().any(char::is_control)
    {
        return Err(AccountError::InvalidLabel);
    }
    Ok(value.to_owned())
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

/// Readable part of an id, from the name given at creation.
fn slug(label: &str) -> String {
    let mut slug = String::new();
    for c in label.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 20 {
            break;
        }
    }
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() || slug == DEFAULT_ACCOUNT {
        "compte".to_owned()
    } else {
        slug.to_owned()
    }
}

fn suffix(attempt: usize) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mixed = nanos
        ^ (u64::from(std::process::id()) << 32)
        ^ COUNTER
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ attempt as u64;
    let mut n = mixed % 36u64.pow(6);
    let mut out = [b'0'; 6];
    for slot in out.iter_mut().rev() {
        *slot = b"0123456789abcdefghijklmnopqrstuvwxyz"[(n % 36) as usize];
        n /= 36;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// A new, signed-out account. Its folder is made with `create_dir`, which fails
/// if it exists: two windows creating at once get two accounts, never one shared.
pub fn create(data_dir: &Path, name: &str) -> Result<Account, AccountError> {
    let name = label(name)?;
    let root = data_dir.join(ACCOUNTS_DIR);
    std::fs::create_dir_all(&root)?;
    orcharness_kernel_platform::restrict_dir(&root)?;
    for attempt in 0..CREATE_ATTEMPTS {
        let id = AccountId::parse(&format!("{}-{}", slug(&name), suffix(attempt)))?;
        let dir = account_dir(data_dir, &id);
        match std::fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
        orcharness_kernel_platform::restrict_dir(&dir)?;
        let meta = Meta {
            label: name,
            created_at_ms: now_ms(),
        };
        if let Err(e) = write_meta(&dir, &meta) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        return Ok(entry(&id, &dir));
    }
    Err(AccountError::Io(std::io::Error::other(
        "no free id for the new account",
    )))
}

/// The default account gets its name too; its creation time stays unknown.
pub fn rename(data_dir: &Path, id: &AccountId, name: &str) -> Result<Account, AccountError> {
    let name = label(name)?;
    if id.is_cli() {
        return Err(AccountError::Borrowed);
    }
    require(data_dir, id)?;
    let dir = account_dir(data_dir, id);
    std::fs::create_dir_all(&dir)?;
    // A malformed file loses only its name: the creation time is kept when readable.
    let created_at_ms = read_meta(&dir)
        .ok()
        .flatten()
        .map_or(0, |m| m.created_at_ms);
    write_meta(
        &dir,
        &Meta {
            label: name,
            created_at_ms,
        },
    )?;
    Ok(entry(id, &dir))
}

/// Signs the account out (`claude auth logout` removes its login, keychain item
/// included), then deletes its folder. Refused for the default account, and the
/// folder stays if Claude Code could not sign out: its login would be orphaned.
/// The caller refuses first when a session uses it.
pub fn remove(config: &ClaudeConfig, data_dir: &Path) -> Result<(), AccountError> {
    let id = &config.account;
    if id.is_default() {
        return Err(AccountError::DefaultIsPermanent);
    }
    if id.is_cli() {
        return Err(AccountError::Borrowed);
    }
    require(data_dir, id)?;
    auth::logout(config).map_err(|source| AccountError::Logout {
        id: id.clone(),
        source,
    })?;
    std::fs::remove_dir_all(account_dir(data_dir, id))?;
    Ok(())
}

impl ClaudeConfig {
    /// Same as [`ClaudeConfig::isolated`], on one account's folder. Only the default
    /// account falls back on the CLI's login; a chosen account that is signed out fails.
    pub fn for_account(data_dir: &Path, account: &AccountId) -> Self {
        let config_dir = account_dir(data_dir, account);
        let isolated = Self::isolated(data_dir);
        Self {
            // A sandboxed engine on the CLI's login works in orcharness's data, never in `~/.claude`.
            work_dir: if account.is_cli() {
                data_dir.join("claude-cli")
            } else {
                config_dir.clone()
            },
            config_dir,
            account: account.clone(),
            cli_fallback: isolated
                .cli_fallback
                .clone()
                .filter(|_| account.is_default()),
            ..isolated
        }
    }

    /// This configuration on the CLI's login, for the default account while it has
    /// none of its own, as Codex's default account does: `None` for any other account,
    /// one billed to the API or to a gateway, or where that login cannot run
    /// ([`CLI_UNCONFINABLE`]).
    pub fn on_cli_login(&self) -> Option<Self> {
        let data_dir = self.cli_fallback.as_deref()?;
        if !self.account.is_default() || !self.secret_env.is_empty() || self.gateway.is_some() {
            return None;
        }
        let cli = Self::for_account(data_dir, &AccountId::cli());
        let cli = Self {
            config_dir: cli.config_dir,
            work_dir: cli.work_dir,
            account: cli.account,
            cli_fallback: None,
            ..self.clone()
        };
        (!cli.cli_unconfinable()).then_some(cli)
    }

    /// Whether the CLI is signed in is asked on the host, in the CLI's own configuration:
    /// the Claude Code binary itself (not the SDK bridge in front of it), unsandboxed.
    pub(crate) fn on_the_host(&self) -> Self {
        Self {
            program: crate::sdk::claude_program(&self.program),
            sandbox: None,
            ..self.clone()
        }
    }

    /// The CLI's login under an engine sandbox that cannot hold it ([`CLI_UNCONFINABLE`]).
    pub fn cli_unconfinable(&self) -> bool {
        CLI_UNCONFINABLE
            && self.account.is_cli()
            && self.sandbox.is_some()
            && self.mode == crate::Mode::Orcharness
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_never_leave_the_accounts_folder() {
        for bad in [
            "", "..", "../x", "a/b", "a\\b", "A", "-x", "x y", "é", ".hidden",
        ] {
            assert!(AccountId::parse(bad).is_err(), "{bad:?}");
        }
        assert!(AccountId::parse(&"a".repeat(MAX_ID + 1)).is_err());
        assert_eq!(
            AccountId::parse("travail-k3j9x1").unwrap().as_str(),
            "travail-k3j9x1"
        );
        assert!(AccountId::parse_or_default(None).unwrap().is_default());
    }

    #[test]
    fn the_default_account_is_claude_home_and_the_others_have_their_folder() {
        let data = Path::new("/data");
        assert_eq!(
            account_dir(data, &AccountId::default()),
            data.join("claude-home")
        );
        let work = AccountId::parse("travail-1").unwrap();
        assert_eq!(
            account_dir(data, &work),
            data.join("claude-accounts/travail-1")
        );
        let config = ClaudeConfig::for_account(data, &work);
        assert_eq!(config.config_dir, data.join("claude-accounts/travail-1"));
        assert_eq!(config.account, work);
        assert_eq!(
            ClaudeConfig::isolated(data).config_dir,
            data.join("claude-home")
        );
    }

    #[test]
    fn accounts_are_created_renamed_and_listed_default_first() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let only = list(data).unwrap();
        assert_eq!(only.len(), 1);
        assert_eq!(
            (only[0].id.as_str(), only[0].label.as_deref()),
            (DEFAULT_ACCOUNT, None)
        );

        let work = create(data, "  Work (Team)  ").unwrap();
        assert!(work.id.starts_with("work-team-"), "{}", work.id);
        assert_eq!(work.label.as_deref(), Some("Work (Team)"));
        let perso = create(data, "Personal").unwrap();
        assert_ne!(work.id, perso.id);
        // Same name, another account: never the same folder.
        let twin = create(data, "Personal").unwrap();
        assert_ne!(twin.id, perso.id);

        let ids: Vec<String> = list(data).unwrap().into_iter().map(|a| a.id).collect();
        assert_eq!(ids[0], DEFAULT_ACCOUNT);
        assert_eq!(ids.len(), 4);

        let default = rename(data, &AccountId::default(), "Personal Max").unwrap();
        assert_eq!(default.label.as_deref(), Some("Personal Max"));
        assert_eq!(
            list(data).unwrap()[0].label.as_deref(),
            Some("Personal Max")
        );
        assert!(rename(data, &AccountId::default(), " \n ").is_err());
        let gone = AccountId::parse("absent-1").unwrap();
        assert!(matches!(
            rename(data, &gone, "x"),
            Err(AccountError::Unknown(_))
        ));
    }

    #[test]
    fn a_malformed_account_file_keeps_the_account_under_its_id() {
        let dir = tempfile::tempdir().unwrap();
        let work = create(dir.path(), "Travail").unwrap();
        let id = AccountId::parse(&work.id).unwrap();
        std::fs::write(account_dir(dir.path(), &id).join(META_FILE), "{ not json").unwrap();
        // A folder that is not an id is not an account.
        std::fs::create_dir_all(dir.path().join(ACCOUNTS_DIR).join("Not An Id")).unwrap();
        let listed = list(dir.path()).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].label.as_deref(), Some(work.id.as_str()));
        assert!(listed[1].error.as_deref().unwrap().contains(META_FILE));
        // Renaming repairs it.
        rename(dir.path(), &id, "Travail").unwrap();
        assert!(list(dir.path()).unwrap()[1].error.is_none());
    }

    #[test]
    fn a_removed_account_is_refused_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let gone = AccountId::parse("work-1").unwrap();
        let error = require(dir.path(), &gone).unwrap_err().to_string();
        assert!(
            error.contains("work-1") && error.contains("another account"),
            "{error}"
        );
        assert!(require(dir.path(), &AccountId::default()).is_ok());
        let config = ClaudeConfig::for_account(dir.path(), &AccountId::default());
        assert!(matches!(
            remove(&config, dir.path()),
            Err(AccountError::DefaultIsPermanent)
        ));
    }

    #[test]
    fn the_cli_login_is_borrowed_never_written() {
        let dir = tempfile::tempdir().unwrap();
        let cli = AccountId::cli();
        assert!(exists(dir.path(), &cli));
        let config = ClaudeConfig::for_account(dir.path(), &cli);
        assert!(config.config_dir.ends_with(".claude"));
        assert_eq!(config.work_dir, dir.path().join("claude-cli"));
        assert!(matches!(
            remove(&config, dir.path()),
            Err(AccountError::Borrowed)
        ));
        assert!(matches!(
            rename(dir.path(), &cli, "x"),
            Err(AccountError::Borrowed)
        ));
        // A folder named like it in claude-accounts is not an account.
        std::fs::create_dir_all(dir.path().join(ACCOUNTS_DIR).join(CLI_ACCOUNT)).unwrap();
        assert_eq!(list(dir.path()).unwrap().len(), 1);
        // Claude Code runs on it without CLAUDE_CONFIG_DIR.
        let mut config = config;
        config.program = vec!["claude".into()];
        let command = config.base_command().unwrap();
        let set = |(key, value): (&std::ffi::OsStr, Option<&std::ffi::OsStr>)| {
            key == "CLAUDE_CONFIG_DIR" && value.is_some()
        };
        assert!(!command.get_envs().any(set));
    }

    #[test]
    fn removing_signs_out_first_and_keeps_the_folder_if_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let work = create(dir.path(), "Travail").unwrap();
        let id = AccountId::parse(&work.id).unwrap();
        let mut config = ClaudeConfig::for_account(dir.path(), &id);
        config.program = vec![dir.path().join("pas-de-claude").into()];
        assert!(matches!(
            remove(&config, dir.path()),
            Err(AccountError::Logout { .. })
        ));
        assert!(account_dir(dir.path(), &id).is_dir());
    }

    /// Under the engine sandbox of Linux and Windows, the CLI's login starts nothing, and the
    /// default account does not fall back on it. macOS runs it there.
    #[test]
    fn the_cli_login_is_refused_where_the_engine_sandbox_cannot_hold_it() {
        let dir = tempfile::tempdir().unwrap();
        let confined = |account: &AccountId| ClaudeConfig {
            sandbox: Some(Default::default()),
            ..ClaudeConfig::for_account(dir.path(), account)
        };
        let cli = confined(&AccountId::cli());
        assert_eq!(cli.cli_unconfinable(), CLI_UNCONFINABLE);
        assert_eq!(cli_login_usable(&cli).is_err(), CLI_UNCONFINABLE);
        let default = confined(&AccountId::default());
        assert_eq!(default.on_cli_login().is_none(), CLI_UNCONFINABLE);
        assert!(!default.cli_unconfinable());
        if CLI_UNCONFINABLE {
            let error = cli.base_command().unwrap_err().to_string();
            assert_eq!(error, CLI_UNCONFINABLE_REASON);
        }
        // Without that sandbox, Claude Code runs on it in place, as in a terminal.
        let bare = ClaudeConfig::for_account(dir.path(), &AccountId::cli());
        assert!(cli_login_usable(&bare).is_ok() && !bare.cli_unconfinable());
        let default = ClaudeConfig::for_account(dir.path(), &AccountId::default());
        assert!(default.on_cli_login().is_some());
    }

    #[test]
    fn the_terminal_sign_in_names_the_folder_of_its_account_alone() {
        let data = Path::new("/data/it's here");
        let sign_in = |id: &AccountId| terminal_sign_in(&ClaudeConfig::for_account(data, id));
        assert_eq!(sign_in(&AccountId::cli()), None);
        let command = sign_in(&AccountId::parse("travail-1").unwrap()).unwrap();
        assert!(command.ends_with(" claude auth login"), "{command}");
        if cfg!(unix) {
            assert_eq!(
                command,
                r"CLAUDE_CONFIG_DIR='/data/it'\''s here/claude-accounts/travail-1' claude auth login"
            );
        } else {
            assert!(command.starts_with("$env:CLAUDE_CONFIG_DIR='") && command.contains("it''s"));
        }
    }

    #[test]
    fn slugs_are_ids() {
        for name in ["Work", "Équipe & co", "!!!", "default", &"x".repeat(80)] {
            let id = format!("{}-{}", slug(name), suffix(0));
            assert!(AccountId::parse(&id).is_ok(), "{id}");
        }
        assert_eq!(slug("default"), "compte");
    }

    #[test]
    fn a_signed_out_default_account_leaves_the_list_only_beside_a_usable_one() {
        let account = |id: &str, borrowed: bool, error: Option<&str>| Account {
            id: id.into(),
            label: None,
            created_at_ms: None,
            error: error.map(Into::into),
            borrowed,
        };
        let ids = |list: Vec<Account>| list.into_iter().map(|a| a.id).collect::<Vec<_>>();
        let cli = account(CLI_ACCOUNT, true, None);
        let default = account(DEFAULT_ACCOUNT, false, None);
        let work = account("work", false, Some("account.json unreadable"));
        let both = || vec![cli.clone(), default.clone()];

        assert_eq!(ids(shown(both(), Some(false))), ["cli"]);
        assert_eq!(ids(shown(both(), Some(true))), ["cli", "default"]);
        // Unknown: its card says why rather than the account vanishing.
        assert_eq!(ids(shown(both(), None)), ["cli", "default"]);
        // Alone, it is the way to sign in.
        assert_eq!(ids(shown(vec![default.clone()], Some(false))), ["default"]);
        // A CLI login that cannot run is no replacement.
        let unusable = account(CLI_ACCOUNT, true, Some("unreadable"));
        assert_eq!(
            ids(shown(vec![unusable, default.clone()], Some(false))),
            ["cli", "default"]
        );
        // An account of orcharness runs even with an unreadable name.
        assert_eq!(ids(shown(vec![default, work], Some(false))), ["work"]);
    }
}
