//! Several ChatGPT subscriptions, one `CODEX_HOME` each, as Claude has one
//! `CLAUDE_CONFIG_DIR` per account. Codex keeps one login per home (the keychain
//! item is named after it, or `auth.json` on Linux and Windows), signs in and renews it
//! there. orcharness never reads a token.
//!
//! The account `default` is `codex-home`, as before, and keeps its fallback on the
//! CLI's login when it has none of its own. The others live in `codex-accounts/<id>/`
//! with an `account.json` (name, creation time, never a secret) and never borrow the
//! CLI's login: a chosen account that is signed out fails, nothing replaces it. The
//! account `cli` is the login of the machine's Codex CLI (`~/.codex`): Codex runs in
//! `codex-cli`, a home that links to that login ([`CodexConfig::on_cli_login`]), and renews it
//! where the CLI keeps it. orcharness never signs it in or out, and it is refused where the
//! engine sandbox cannot hold it ([`crate::cli_unconfinable`]).
use crate::auth;
use crate::client::ClientError;
use crate::CodexConfig;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// The account every Codex task had before there were several: `codex-home`.
pub const DEFAULT_ACCOUNT: &str = orcharness_kernel_core::engine::DEFAULT_ACCOUNT;
/// The login of the machine's own Codex CLI.
pub const CLI_ACCOUNT: &str = "cli";
/// Folder of the other accounts, in the data directory.
pub const ACCOUNTS_DIR: &str = "codex-accounts";
/// Home of the default account, in the data directory.
pub const DEFAULT_HOME: &str = "codex-home";
/// Home the engine runs in on the CLI's login: it holds a link to it, and none of its own.
pub const CLI_ENGINE_HOME: &str = "codex-cli";
const META_FILE: &str = "account.json";
const MAX_ID: usize = 40;
const MAX_LABEL: usize = 60;
/// Generated ids tried before giving up: another window may create at the same time.
const CREATE_ATTEMPTS: usize = 16;

/// Invalid account metadata or an account operation that could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum AccountError {
    /// The account identifier cannot safely name a managed directory.
    #[error("invalid ChatGPT account id: {0:?}")]
    InvalidId(String),
    /// The trimmed label is empty, too long or contains a control character.
    #[error("invalid account name: 1 to {MAX_LABEL} characters, no line break")]
    InvalidLabel,
    /// No managed account exists under the supplied identifier.
    #[error("ChatGPT account \"{0}\" does not exist on this machine: pick another account in the model picker")]
    Unknown(String),
    /// The default managed account can be signed out but keeps its directory entry.
    #[error("the main ChatGPT account cannot be removed: it can only sign out")]
    DefaultIsPermanent,
    /// The requested operation belongs to the Codex CLI's own login.
    #[error("the CLI account belongs to Codex: orcharness does not rename, sign in, sign out or remove it (`codex logout` in a terminal)")]
    Borrowed,
    /// The CLI login could not be borrowed from its local file-backed credential.
    #[error("the Codex CLI login is not found (`codex login` in a terminal, with file storage): pick another account in the model picker")]
    CliSignedOut,
    /// Signing out failed, so removal leaves the account registered.
    #[error("ChatGPT account \"{id}\": cannot sign out ({source}); the account is not removed")]
    Logout {
        /// Managed account that remains registered.
        id: String,
        /// App-server error that prevented sign-out.
        source: ClientError,
    },
    /// The account directory or its metadata could not be read or written.
    #[error("ChatGPT account: {0}")]
    Io(#[from] std::io::Error),
}

/// Lowercase ASCII letters, digits and `-`, starting with a letter or digit: nothing
/// that could climb out of `codex-accounts`.
fn check_id(id: &str) -> Result<(), AccountError> {
    let valid = !id.is_empty()
        && id.len() <= MAX_ID
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && id.as_bytes()[0].is_ascii_alphanumeric();
    if valid {
        Ok(())
    } else {
        Err(AccountError::InvalidId(id.to_owned()))
    }
}

fn is_owned_folder(id: &str) -> bool {
    id != DEFAULT_ACCOUNT && id != CLI_ACCOUNT
}

/// `CODEX_HOME` the engine runs in for an account; it may not exist yet ([`exists`]).
/// An invalid id gets no folder of `codex-accounts`: [`require`] refuses it first.
pub fn account_dir(data_dir: &Path, id: &str) -> PathBuf {
    match id {
        DEFAULT_ACCOUNT => data_dir.join(DEFAULT_HOME),
        CLI_ACCOUNT => data_dir.join(CLI_ENGINE_HOME),
        _ => data_dir.join(ACCOUNTS_DIR).join(id),
    }
}

/// The CLI keeps a login in a file. Codex says whose it is, once it runs on it.
fn cli_signed_in() -> bool {
    auth::cli_home().is_some_and(|home| auth::cli_login_file(&home).is_some())
}

/// The default account always exists: Codex creates its home on first use.
pub fn exists(data_dir: &Path, id: &str) -> bool {
    match id {
        DEFAULT_ACCOUNT => true,
        CLI_ACCOUNT => cli_signed_in(),
        _ => check_id(id).is_ok() && account_dir(data_dir, id).is_dir(),
    }
}

/// Fails with an actionable message for an account removed since it was chosen, or
/// a CLI login gone. Never another account instead.
pub fn require(data_dir: &Path, id: &str) -> Result<(), AccountError> {
    check_id(id)?;
    if exists(data_dir, id) {
        Ok(())
    } else if id == CLI_ACCOUNT {
        Err(AccountError::CliSignedOut)
    } else {
        Err(AccountError::Unknown(id.to_owned()))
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

fn entry(id: &str, dir: &Path) -> Account {
    let (meta, error) = match read_meta(dir) {
        Ok(meta) => (meta, None),
        Err(error) => (None, Some(error)),
    };
    let label = meta
        .as_ref()
        .map(|m| m.label.clone())
        .filter(|l| !l.trim().is_empty());
    Account {
        id: id.to_owned(),
        label: label.or_else(|| (id != DEFAULT_ACCOUNT).then(|| id.to_owned())),
        created_at_ms: meta.map(|m| m.created_at_ms).filter(|at| *at > 0),
        error,
        borrowed: false,
    }
}

/// The default account first, then the others by creation. A folder whose name is
/// not an id is not an account of orcharness's: it is left alone.
pub fn list(data_dir: &Path) -> Result<Vec<Account>, AccountError> {
    let mut accounts = vec![entry(
        DEFAULT_ACCOUNT,
        &account_dir(data_dir, DEFAULT_ACCOUNT),
    )];
    let read = match std::fs::read_dir(data_dir.join(ACCOUNTS_DIR)) {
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
            .filter(|name| check_id(name).is_ok() && is_owned_folder(name))
            .map(str::to_owned)
        else {
            continue;
        };
        others.push(entry(&id, &item.path()));
    }
    others.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
    accounts.extend(others);
    Ok(accounts)
}

/// The CLI's login, when it keeps one in a file; listed first by the callers. `None` when
/// signed out, or kept in the system keyring.
pub fn cli_account() -> Option<Account> {
    cli_signed_in().then(|| Account {
        id: CLI_ACCOUNT.to_owned(),
        label: None,
        created_at_ms: None,
        error: None,
        borrowed: true,
    })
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
    if slug.is_empty() || slug == DEFAULT_ACCOUNT || slug == CLI_ACCOUNT {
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

/// A new, signed-out account. Its folder is made with `create_dir`, which fails if
/// it exists: two windows creating at once get two accounts, never one shared.
pub fn create(data_dir: &Path, name: &str) -> Result<Account, AccountError> {
    let name = label(name)?;
    let root = data_dir.join(ACCOUNTS_DIR);
    std::fs::create_dir_all(&root)?;
    orcharness_kernel_platform::restrict_dir(&root)?;
    for attempt in 0..CREATE_ATTEMPTS {
        let id = format!("{}-{}", slug(&name), suffix(attempt));
        check_id(&id)?;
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
pub fn rename(data_dir: &Path, id: &str, name: &str) -> Result<Account, AccountError> {
    let name = label(name)?;
    if id == CLI_ACCOUNT {
        return Err(AccountError::Borrowed);
    }
    require(data_dir, id)?;
    let dir = account_dir(data_dir, id);
    std::fs::create_dir_all(&dir)?;
    orcharness_kernel_platform::restrict_dir(&dir)?;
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

/// Refuses what orcharness may not sign in or out: the CLI's login belongs to Codex.
pub fn require_own(data_dir: &Path, id: &str) -> Result<(), AccountError> {
    if id == CLI_ACCOUNT {
        return Err(AccountError::Borrowed);
    }
    require(data_dir, id)
}

/// Signs the account out (`account/logout` in its own home, which removes its login,
/// keychain item included), then deletes its folder. `config` runs Codex outside the
/// sandbox on that home ([`CodexConfig::own_account`]). Refused for the default
/// account and the CLI's; the folder stays if Codex could not sign out, its login
/// would be orphaned. The caller refuses first when a session uses it.
pub fn remove(config: &CodexConfig, data_dir: &Path, id: &str) -> Result<(), AccountError> {
    if id == DEFAULT_ACCOUNT {
        return Err(AccountError::DefaultIsPermanent);
    }
    require_own(data_dir, id)?;
    let dir = account_dir(data_dir, id);
    if config.codex_home != dir || config.cli_home.is_some() || config.on_cli {
        return Err(AccountError::Io(std::io::Error::other(
            "Codex configuration on a folder other than the removed account's",
        )));
    }
    let logout = config
        .connect()
        .and_then(|mut server| auth::logout(&mut server));
    logout.map_err(|source| AccountError::Logout {
        id: id.to_owned(),
        source,
    })?;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

impl CodexConfig {
    /// This configuration on one account, to run the engine, read its models or its
    /// quotas. `default` keeps the behaviour from before the accounts exactly:
    /// `codex-home`, else the CLI's login. `cli` is that login alone. Any other runs on
    /// its own home and never borrows the CLI's login: signed out, it fails.
    pub fn on_account(mut self, data_dir: &Path, id: &str) -> Self {
        self.codex_home = account_dir(data_dir, id);
        self.cli_home = None;
        self.on_cli = id == CLI_ACCOUNT;
        if self.on_cli {
            self.credentials_store = Some("file".into());
        }
        match id {
            DEFAULT_ACCOUNT | CLI_ACCOUNT => self.with_cli_login(),
            _ => self,
        }
    }

    /// This configuration on an account's own home, to sign it in or out: never the
    /// CLI's login, which only Codex's CLI signs in and out.
    pub fn own_account(mut self, data_dir: &Path, id: &str) -> Self {
        self.codex_home = account_dir(data_dir, id);
        self.cli_home = None;
        self.on_cli = false;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_never_leave_the_accounts_folder() {
        let dir = tempfile::tempdir().unwrap();
        for bad in ["", "..", "../x", "a/b", "a\\b", "A", "-x", "x y", "é"] {
            assert!(
                matches!(require(dir.path(), bad), Err(AccountError::InvalidId(_))),
                "{bad:?}"
            );
            assert!(!exists(dir.path(), bad), "{bad:?}");
        }
    }

    #[test]
    fn the_default_account_is_codex_home_and_the_others_have_their_folder() {
        let data = Path::new("/data");
        assert_eq!(account_dir(data, DEFAULT_ACCOUNT), data.join("codex-home"));
        assert_eq!(account_dir(data, CLI_ACCOUNT), data.join("codex-cli"));
        assert_eq!(
            account_dir(data, "travail-1"),
            data.join("codex-accounts/travail-1")
        );
        // The default home is the one the engine had before the accounts.
        assert_eq!(
            CodexConfig::isolated(data).codex_home,
            account_dir(data, DEFAULT_ACCOUNT)
        );
    }

    /// Only the default account (as before) and the CLI's borrow the CLI's login: a
    /// chosen account of orcharness signed out is never replaced by it.
    #[test]
    fn only_the_default_and_cli_accounts_fall_back_on_the_cli_login() {
        let data = Path::new("/data");
        let base = || CodexConfig::isolated(data);
        let default = base().on_account(data, DEFAULT_ACCOUNT);
        assert_eq!(default.codex_home, data.join("codex-home"));
        assert_eq!(default.cli_home, auth::cli_home());
        let cli = base().on_account(data, CLI_ACCOUNT);
        assert_eq!(cli.codex_home, data.join("codex-cli"));
        assert_eq!(cli.cli_home, auth::cli_home());
        let work = base().with_cli_login().on_account(data, "travail-1");
        assert_eq!(work.codex_home, data.join("codex-accounts/travail-1"));
        assert_eq!(work.cli_home, None);
        // Signing in or out works on the account's own home alone.
        let own = base().with_cli_login().own_account(data, DEFAULT_ACCOUNT);
        assert_eq!(
            (own.codex_home, own.cli_home),
            (data.join("codex-home"), None)
        );
    }

    #[test]
    fn accounts_are_created_renamed_and_listed_default_first() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        assert_eq!(list(data).unwrap().len(), 1);
        let work = create(data, "  Work (Team)  ").unwrap();
        assert!(work.id.starts_with("work-team-"), "{}", work.id);
        assert!(account_dir(data, &work.id).is_dir());
        let twin = create(data, "Work (Team)").unwrap();
        assert_ne!(work.id, twin.id);
        // Never named like a reserved account.
        assert!(create(data, "cli").unwrap().id.starts_with("compte-"));
        let ids: Vec<String> = list(data).unwrap().into_iter().map(|a| a.id).collect();
        assert_eq!(ids[0], DEFAULT_ACCOUNT);
        assert_eq!(ids.len(), 4);
        let renamed = rename(data, &work.id, "Équipe").unwrap();
        assert_eq!(renamed.label.as_deref(), Some("Équipe"));
        assert!(matches!(
            rename(data, "absent-1", "x"),
            Err(AccountError::Unknown(_))
        ));
        // A folder that is not an id, or named like the CLI's, is not an account.
        std::fs::create_dir_all(data.join(ACCOUNTS_DIR).join("Not An Id")).unwrap();
        std::fs::create_dir_all(data.join(ACCOUNTS_DIR).join(CLI_ACCOUNT)).unwrap();
        assert_eq!(list(data).unwrap().len(), 4);
    }

    #[test]
    fn a_removed_account_is_refused_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let error = require(dir.path(), "work-1").unwrap_err().to_string();
        assert!(
            error.contains("work-1") && error.contains("another account"),
            "{error}"
        );
        assert!(require(dir.path(), DEFAULT_ACCOUNT).is_ok());
    }

    #[test]
    fn the_cli_login_and_the_default_account_are_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let config = CodexConfig::isolated(dir.path());
        assert!(matches!(
            remove(&config, dir.path(), DEFAULT_ACCOUNT),
            Err(AccountError::DefaultIsPermanent)
        ));
        assert!(matches!(
            remove(&config, dir.path(), CLI_ACCOUNT),
            Err(AccountError::Borrowed)
        ));
        assert!(matches!(
            rename(dir.path(), CLI_ACCOUNT, "x"),
            Err(AccountError::Borrowed)
        ));
        assert!(matches!(
            require_own(dir.path(), CLI_ACCOUNT),
            Err(AccountError::Borrowed)
        ));
    }

    #[test]
    fn removing_signs_out_first_and_keeps_the_folder_if_that_fails() {
        let dir = tempfile::tempdir().unwrap();
        let work = create(dir.path(), "Travail").unwrap();
        let mut config = CodexConfig::isolated(dir.path()).own_account(dir.path(), &work.id);
        config.program = vec![dir.path().join("pas-de-codex").into()];
        assert!(matches!(
            remove(&config, dir.path(), &work.id),
            Err(AccountError::Logout { .. })
        ));
        assert!(account_dir(dir.path(), &work.id).is_dir());
        // Nor with a configuration on another home.
        let other = CodexConfig::isolated(dir.path());
        assert!(matches!(
            remove(&other, dir.path(), &work.id),
            Err(AccountError::Io(_))
        ));
        assert!(account_dir(dir.path(), &work.id).is_dir());
    }
}
