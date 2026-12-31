//! Engine accounts: reading them, logging in and out, installing the pinned Codex,
//! and the accounts of an engine that has several (one subscription and one folder
//! each), kept by its entry of the registry (`engines::AccountBook`).

use crate::accounts::{self, LoginEnd};
use crate::engines::{AccountId, EngineAccount, EngineChoice, Listing};
use crate::hub::TaskState;
use crate::providers::instance_of;
use crate::session::{Session, TaskView};
use crate::HarnessHost;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Longest address passed to `claude auth login --email`.
const MAX_EMAIL: usize = 254;

fn is_claude_sign_in(url: &str) -> bool {
    ["https://claude.com/", "https://claude.ai/"]
        .iter()
        .any(|origin| url.starts_with(origin))
}

/// Opens a link a machine handed back: only Claude's own sign-in page reaches
/// this browser, whatever that machine answers.
pub fn open_sign_in(url: &str) -> Result<(), String> {
    if !is_claude_sign_in(url) {
        return Err("sign-in link refused".into());
    }
    orcharness_kernel_platform::open_https(url).map_err(|e| e.to_string())
}

/// The account a call names; absent from a window older than the accounts: the default one.
pub fn account_id(value: Option<&str>) -> Result<AccountId, String> {
    AccountId::parse_or_default(value).map_err(|e| e.to_string())
}

/// Goes to Claude Code's command line: an address, never an option.
pub fn email(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let valid = value.len() <= MAX_EMAIL
        && !value.starts_with('-')
        && value.split_once('@').is_some_and(|(user, domain)| {
            !user.is_empty() && domain.contains('.') && !domain.starts_with('.')
        })
        && !value.chars().any(|c| c.is_whitespace() || c.is_control());
    if valid {
        Ok(Some(value.to_owned()))
    } else {
        Err("invalid email address".into())
    }
}

fn provider(name: &str) -> Result<&'static str, String> {
    match name {
        "chatgpt" => Ok("chatgpt"),
        "claude" => Ok("claude"),
        "grok" => Ok("grok"),
        other => Err(format!("unknown provider: {other}")),
    }
}

/// Sign-ins, sign-outs and removals are held per provider instance (`providers`):
/// two accounts of one engine may sign in at once, and two engines' accounts of the
/// same name are never confused. The key is `<engine>:<instance>`, so that what runs
/// on an engine's instances is found by its prefix.
///
/// Every instance holds its own credentials today, so its own key is its whole
/// group. A borrowed login (`cli`) is refused here before any key: orcharness never
/// signs it in or out, nor erases it. When instances come to share a connection (an
/// ACP agent's providers, `credentialBinding` of T3 Code), their binding goes into
/// this key, so that one change of that connection holds the whole group.
fn login_key(provider: &str, account: &AccountId) -> Result<String, String> {
    let engine = EngineChoice::of_provider(provider)
        .ok_or_else(|| format!("unknown provider: {provider}"))?;
    Ok(format!("{}:{}", engine.id(), instance_of(engine, account)))
}

/// A borrowed login belongs to its CLI: orcharness uses it, and never signs it in or out
/// nor removes it, whatever the engine.
fn refuse_borrowed(account: &AccountId) -> Result<(), String> {
    if account.is_cli() {
        return Err("the CLI account belongs to its program: orcharness never signs it in, signs it out or removes it".into());
    }
    Ok(())
}

#[cfg(test)]
pub(crate) type LoginRunner = fn(&Path, &accounts::Login) -> Result<LoginEnd, String>;

impl HarnessHost {
    /// Accounts are read through app-server and Claude Code: never without the sandbox.
    /// One account at a time: ChatGPT starts app-server, Claude answers sooner.
    pub fn account(
        &self,
        provider: &str,
        account: &AccountId,
    ) -> Result<accounts::AccountView, String> {
        let ready = self.ready_ref()?;
        if let Some(engine) = EngineChoice::of_provider(provider) {
            self.may_ask(engine)?;
        }
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        // An ACP agent is its own provider: its program and its providers' connections.
        if let Some(engine) = EngineChoice::of_provider(provider) {
            if let Ok(agent) = engine.agent_setup() {
                let program = engine.program_rechecked(&ready.data_dir);
                return Ok(accounts::agent(agent, &ready.data_dir, program.as_ref()));
            }
        }
        let view = match self::provider(provider)? {
            "chatgpt" => accounts::chatgpt(&ready.data_dir, account),
            "grok" => accounts::grok::account_with_quota(&ready.data_dir, account),
            _ => accounts::claude(&ready.data_dir, ready.harness.journal(), account),
        };
        if let Some(engine) = EngineChoice::of_provider(provider) {
            self.remember_read(engine, account, &view);
        }
        Ok(view)
    }

    /// The rules of the organization, read before the program of `engine` starts for anything
    /// but a turn.
    pub(crate) fn may_ask(&self, engine: EngineChoice) -> Result<(), String> {
        let harness = &self.ready_ref()?.harness;
        harness.org_may_ask(engine.id()).map_err(|e| e.to_string())
    }

    /// What a read says the account is signed in as, kept for the listing of duplicates
    /// (`providers::identity`): read here, never by a probe of its own. A read only adds:
    /// a login that expired reads as signed out without an error (the CLI's, and the
    /// default account that borrows it), yet it is still the same account. Only a
    /// sign-out or a removal forgets it.
    pub(crate) fn remember_read(
        &self,
        engine: EngineChoice,
        account: &AccountId,
        view: &accounts::AccountView,
    ) {
        if view.connected {
            self.remember_account(
                engine,
                account,
                true,
                view.email.as_deref(),
                view.organization.as_deref(),
            );
        }
    }

    /// Signs out the selected managed account and invalidates its remembered identity.
    pub fn logout(&self, provider: &str, account: &AccountId) -> Result<(), String> {
        self.logout_with(provider, account, |provider, data_dir| match provider {
            "chatgpt" => accounts::logout_chatgpt(data_dir, account),
            "grok" => accounts::grok::logout(data_dir, account),
            _ => accounts::logout_claude(data_dir, account),
        })?;
        if let Some(engine) = EngineChoice::of_provider(provider) {
            self.remember_account(engine, account, false, None, None);
        }
        Ok(())
    }

    fn logout_with(
        &self,
        provider: &str,
        account: &AccountId,
        sign_out: impl FnOnce(&'static str, &Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        let provider = self::provider(provider)?;
        refuse_borrowed(account)?;
        let _held = self.reserve(provider, account, AccountOp::SignOut)?;
        if let Some(engine) = EngineChoice::of_provider(provider) {
            if self.sessions()?.values().any(|session| {
                let view = session.view();
                works_on(&view, engine, account)
                    && matches!(view.state, TaskState::Starting | TaskState::Running)
            }) {
                return Err("Wait for the current turn to finish before signing out".into());
            }
        }
        sign_out(provider, &ready.data_dir)
    }

    /// Signs in to one provider and returns once it is over. `on_url` gets the
    /// link to open by hand when the browser did not start. A cancel ends it
    /// without an error: the user chose it.
    pub fn login(
        &self,
        provider: &str,
        account: &AccountId,
        email: Option<&str>,
        on_url: impl Fn(&str) + Send + 'static,
    ) -> Result<LoginEnd, String> {
        self.login_with_method(provider, account, email, None, None, on_url)
    }

    pub(crate) fn login_with_method(
        &self,
        provider: &str,
        account: &AccountId,
        email: Option<&str>,
        method: Option<orcharness_rpc::accounts::LoginMethod>,
        connection_closed: Option<Arc<AtomicBool>>,
        on_url: impl Fn(&str) + Send + 'static,
    ) -> Result<LoginEnd, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let provider = self::provider(provider)?;
        refuse_borrowed(account)?;
        match (provider, method) {
            ("grok", Some(orcharness_rpc::accounts::LoginMethod::Browser)) => {
                return Err("Grok sign-in requires a device code".into());
            }
            ("grok", _) if email.is_some() => {
                return Err("Grok sign-in does not take an email".into())
            }
            ("claude", Some(_)) => {
                return Err("loginMethod is only available for ChatGPT and Grok".into())
            }
            _ => {}
        }
        let mut login = accounts::Login::default();
        login.method = method;
        login.connection_closed = connection_closed;
        let login = Arc::new(login);
        let _held = self.reserve_sign_in(provider, account, &login)?;
        // After insertion, disconnect finds us under the reservation lock. If
        // it ran before the insertion, skip the provider altogether.
        if login
            .connection_closed
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Ok(LoginEnd::Cancelled);
        }
        let run = || {
            orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
            if provider == "chatgpt" {
                accounts::login_chatgpt(&ready.data_dir, account, &login, on_url)
                    .map(|()| LoginEnd::Connected)
            } else if provider == "grok" {
                accounts::grok::login(&ready.data_dir, account, &login)
                    .map(|()| LoginEnd::Connected)
            } else {
                let seen = Arc::clone(&login);
                accounts::login_claude(&ready.data_dir, account, email, &login, move |url| {
                    seen.set_url(url);
                    on_url(url);
                })
            }
        };
        #[cfg(test)]
        let result = match *ready.reset_login.lock().unwrap() {
            Some(runner) => runner(&ready.data_dir, &login),
            None => run(),
        };
        #[cfg(not(test))]
        let result = run();
        login.clear_prompt();
        // Some providers surface cancellation as an error.
        let end = match result {
            Err(_) if login.is_cancelled() => Ok(LoginEnd::Cancelled),
            result => result,
        }?;
        // Signed in to an account another instance already is: signed out again, never
        // the other (`providers::identity`).
        if matches!(end, LoginEnd::Connected) {
            if let Some(engine) = EngineChoice::of_provider(provider) {
                let data_dir = &ready.data_dir;
                self.settle_sign_in(
                    engine,
                    account,
                    |account| accounts::signed_in_as(provider, data_dir, account),
                    || match provider {
                        "chatgpt" => accounts::logout_chatgpt(data_dir, account),
                        "grok" => accounts::grok::logout(data_dir, account),
                        _ => accounts::logout_claude(data_dir, account),
                    },
                )?;
            }
        }
        Ok(end)
    }

    /// Takes the account for `op` until the returned guard drops, or says what
    /// already runs on it. Checked and taken under one lock: nothing slips between.
    fn reserve(
        &self,
        provider: &str,
        account: &AccountId,
        op: AccountOp,
    ) -> Result<Reserved<'_>, String> {
        let ready = self.ready_ref()?;
        let key = login_key(provider, account)?;
        let mut held = ready.logins.lock().map_err(|e| e.to_string())?;
        if let Some(running) = held.get(&key) {
            return Err(running.refuses(&op).into());
        }
        held.insert(key.clone(), op);
        Ok(Reserved {
            held: &ready.logins,
            key,
        })
    }

    fn reserve_sign_in(
        &self,
        provider: &str,
        account: &AccountId,
        login: &Arc<accounts::Login>,
    ) -> Result<Reserved<'_>, String> {
        self.reserve(provider, account, AccountOp::SignIn(Arc::clone(login)))
    }

    /// Something runs on an account of `provider` now: a sign-in, a sign-out or a removal.
    pub(crate) fn provider_busy(&self, provider: &str) -> Result<bool, String> {
        let Some(engine) = EngineChoice::of_provider(provider) else {
            return Ok(false);
        };
        let prefix = format!("{}:", engine.id());
        let held = self.ready_ref()?.logins.lock().map_err(|e| e.to_string())?;
        Ok(held.keys().any(|key| key.starts_with(&prefix)))
    }

    fn login_in_progress(
        &self,
        provider: &str,
        account: &AccountId,
    ) -> Result<Arc<accounts::Login>, String> {
        let key = login_key(provider, account)?;
        match self
            .ready_ref()?
            .logins
            .lock()
            .map_err(|e| e.to_string())?
            .get(&key)
        {
            Some(AccountOp::SignIn(login)) => Ok(Arc::clone(login)),
            _ => Err("no sign-in in progress".to_owned()),
        }
    }

    /// Installs the pinned Codex and returns once it is over: `harness_install_codex`,
    /// which a machine keeps for a window older than `harness_engine_install`.
    pub fn install_codex(&self, on_progress: impl Fn(u64, Option<u64>)) -> Result<(), String> {
        self.install_engine(EngineChoice::parse("codex")?, on_progress)
    }

    /// Requests cancellation of the current engine installation.
    pub fn cancel_install(&self) -> Result<(), String> {
        let ready = self.ready_ref()?;
        ready.install_cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Requests cancellation of the account's pending sign-in.
    pub fn cancel_login(&self, provider: &str, account: &AccountId) -> Result<(), String> {
        self.login_in_progress(provider, account)?.cancel();
        Ok(())
    }

    /// Cancel only the attempts owned by this connection. The same account
    /// can already have been retried from another window.
    pub(crate) fn cancel_disconnected_logins(&self, connection: &Arc<AtomicBool>) {
        let Ok(ready) = self.ready_ref() else { return };
        let held = ready.logins.lock().unwrap_or_else(|e| e.into_inner());
        for operation in held.values() {
            if let AccountOp::SignIn(login) = operation {
                if login
                    .connection_closed
                    .as_ref()
                    .is_some_and(|owner| Arc::ptr_eq(owner, connection))
                {
                    login.cancel();
                }
            }
        }
    }

    /// The link of the sign-in in progress, once the engine printed it.
    pub fn login_url(&self, provider: &str, account: &AccountId) -> Result<Option<String>, String> {
        self.read_sign_in(provider, account, accounts::Login::url)
    }

    /// The URL and code of a sign-in by device code in progress, once the engine printed them.
    pub fn login_device_code(
        &self,
        provider: &str,
        account: &AccountId,
    ) -> Result<Option<accounts::DeviceCode>, String> {
        self.read_sign_in(provider, account, accounts::Login::device_code)
    }

    fn read_sign_in<T>(
        &self,
        provider: &str,
        account: &AccountId,
        read: impl FnOnce(&accounts::Login) -> Option<T>,
    ) -> Result<Option<T>, String> {
        let key = login_key(provider, account)?;
        let held = self.ready_ref()?.logins.lock().map_err(|e| e.to_string())?;
        Ok(match held.get(&key) {
            Some(AccountOp::SignIn(login)) => read(login),
            _ => None,
        })
    }

    /// The accounts of an engine that has several, in the order its entry lists
    /// them (the CLI's login first, then orcharness's default account).
    /// Each flagged when signed in to the same account as one listed before it
    /// (`duplicateOf`, from the identities already read: `providers::identity`).
    pub fn engine_accounts(
        &self,
        engine: EngineChoice,
    ) -> Result<Vec<crate::providers::ListedAccount>, String> {
        let book = engine.accounts()?;
        let ready = self.ready_ref()?;
        let signing_in =
            |account: &AccountId| self.login_in_progress(engine.provider(), account).is_ok();
        let accounts = book.list(&Listing {
            data_dir: &ready.data_dir,
            signing_in: &signing_in,
        })?;
        Ok(crate::providers::flag_accounts(
            &ready.data_dir,
            engine,
            accounts,
        ))
    }

    /// Where an account keeps its login (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GROK_HOME`), for a session that the harness beside this one runs; a path, never a credential. The
    /// CLI's login has none, nor the default account while it runs on that login, as a task of
    /// this harness does.
    pub fn engine_account_home(
        &self,
        engine: EngineChoice,
        account: &AccountId,
    ) -> Result<Option<std::path::PathBuf>, String> {
        use orcharness_kernel_engine_claude::{auth, ClaudeConfig};
        let provider = engine.provider();
        if !matches!(provider, "claude" | "chatgpt" | "grok") {
            return Err("only a Claude, ChatGPT or Grok account has a folder to run on".into());
        }
        let data_dir = &self.ready_ref()?.data_dir;
        (engine.accounts()?.require)(data_dir, account)?;
        if account.is_cli() {
            return Ok(None);
        }
        if provider == "grok" {
            return accounts::grok::home_to_run_on(data_dir, account);
        }
        if provider == "chatgpt" {
            use orcharness_kernel_engine_codex::CodexConfig;
            let own = CodexConfig::isolated(data_dir).on_account(data_dir, account.as_str());
            if own.on_cli_login().is_none() {
                return Ok(Some(own.codex_home));
            }
            // Codex says who runs there.
            let program = engine.program(data_dir);
            let config = crate::engines::codex_account_config(data_dir, account, program.as_ref())?;
            let runs = config.resolve_login().map_err(|e| e.to_string())?;
            return Ok((!runs.on_cli).then_some(runs.codex_home));
        }
        let config = ClaudeConfig::for_account(data_dir, account);
        if config.on_cli_login().is_some()
            && !auth::status(&config).map_err(|e| e.to_string())?.logged_in
        {
            return Ok(None);
        }
        Ok(Some(config.config_dir))
    }

    /// Creates a signed-out account for an engine that keeps an account book.
    pub fn create_engine_account(
        &self,
        engine: EngineChoice,
        name: &str,
    ) -> Result<EngineAccount, String> {
        engine.accounts()?.create(&self.ready_ref()?.data_dir, name)
    }

    /// Changes the display name of an engine account without changing its ID.
    pub fn rename_engine_account(
        &self,
        engine: EngineChoice,
        account: &AccountId,
        name: &str,
    ) -> Result<EngineAccount, String> {
        engine
            .accounts()?
            .rename(&self.ready_ref()?.data_dir, account, name)
    }

    /// Signs the account out, then removes its folder. Refused while a session
    /// runs on it or a sign-out of it is in progress. A sign-in in progress (an
    /// account just added, whose browser page was left) is cancelled first, and
    /// the removal waits for its `claude auth login` to have exited: it would
    /// otherwise write the folder being deleted. Held until the folder is gone,
    /// so no sign-in or session starts meanwhile.
    pub fn remove_engine_account(
        &self,
        engine: EngineChoice,
        account: &AccountId,
    ) -> Result<(), String> {
        let book = engine.accounts()?;
        refuse_borrowed(account)?;
        self.remove_engine_account_with(engine, account, SIGN_IN_STOP, |data_dir| {
            book.remove(data_dir, account)
        })
    }

    fn remove_engine_account_with(
        &self,
        engine: EngineChoice,
        account: &AccountId,
        stop_wait: Duration,
        remove: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<(), String> {
        let ready = self.ready_ref()?;
        orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
        // Checked before cancelling anything, an account in use keeps its sign-in;
        // released at once, the wait below must not hold it.
        drop(self.sessions_using(engine, account)?);
        // Waited for outside the sessions lock, which every session takes.
        let _held = self.reserve_removal(engine.provider(), account, stop_wait)?;
        // Held across the removal: no session of this account starts meanwhile.
        let _sessions = self.sessions_using(engine, account)?;
        remove(&ready.data_dir)
    }

    /// The sessions lock, once no open session works on the instance of `engine` and
    /// `account`: a session of another engine on an account of the same name does not count.
    fn sessions_using(
        &self,
        engine: EngineChoice,
        account: &AccountId,
    ) -> Result<MutexGuard<'_, HashMap<String, Session>>, String> {
        let sessions = self.sessions()?;
        let users = sessions
            .values()
            .filter(|session| works_on(&session.view(), engine, account))
            .count();
        if users > 0 {
            return Err(format!(
                "{users} session(s) working with this account: close them or move them to another account before removing it"
            ));
        }
        Ok(sessions)
    }

    /// Takes the account for its removal. A sign-in holding it is cancelled, then
    /// waited for: its guard drops only once Claude Code's login process has
    /// exited (`login_detached` kills and waits for it), so the folder is no
    /// longer written. A sign-out is not interrupted. Past `wait`, the sign-in
    /// that would not stop keeps the account and the removal says so.
    fn reserve_removal(
        &self,
        provider: &str,
        account: &AccountId,
        wait: Duration,
    ) -> Result<Reserved<'_>, String> {
        let ready = self.ready_ref()?;
        let key = login_key(provider, account)?;
        let deadline = Instant::now() + wait;
        loop {
            {
                let mut held = ready.logins.lock().map_err(|e| e.to_string())?;
                match held.get(&key) {
                    None => {
                        held.insert(key.clone(), AccountOp::Removal);
                        return Ok(Reserved {
                            held: &ready.logins,
                            key,
                        });
                    }
                    Some(AccountOp::SignIn(login)) => login.cancel(),
                    Some(running) => return Err(running.refuses(&AccountOp::Removal).into()),
                }
            }
            if Instant::now() >= deadline {
                return Err(
                    "the sign-in in progress on this account did not stop: try again in a moment"
                        .into(),
                );
            }
            std::thread::sleep(SIGN_IN_POLL);
        }
    }
}

/// An open session works on the instance of `engine` and `account`.
fn works_on(view: &TaskView, engine: EngineChoice, account: &AccountId) -> bool {
    view.instance == instance_of(engine, account).as_str()
        && !matches!(view.state, TaskState::Closed | TaskState::Failed)
}

/// How long a removal waits for the sign-in it cancelled: Claude Code's login
/// stops within its 100 ms poll, but a `claude auth status` around it may run
/// up to its 30 s request timeout without looking at the cancel.
const SIGN_IN_STOP: Duration = Duration::from_secs(40);
const SIGN_IN_POLL: Duration = Duration::from_millis(50);

/// What runs on an account of this machine, one at a time per provider instance:
/// a sign-in writes the folder that a sign-out empties and a removal deletes. The RPC
/// of a machine run each call on its own thread, so the three may otherwise overlap.
pub(crate) enum AccountOp {
    SignIn(Arc<accounts::Login>),
    SignOut,
    Removal,
}

impl AccountOp {
    /// Why `next` is refused while this one runs.
    fn refuses(&self, next: &AccountOp) -> &'static str {
        match (self, next) {
            (AccountOp::SignIn(_), AccountOp::SignIn(_)) => "sign-in already in progress",
            (AccountOp::SignIn(_), _) => {
                "a sign-in to this account is in progress: cancel it first"
            }
            (AccountOp::SignOut, _) => "a sign-out of this account is in progress",
            (AccountOp::Removal, _) => "this account is being removed",
        }
    }
}

/// Holds an account of this machine until dropped, even when its operation fails or panics.
struct Reserved<'a> {
    held: &'a Mutex<HashMap<String, AccountOp>>,
    key: String,
}

impl Drop for Reserved<'_> {
    fn drop(&mut self) {
        // A poisoned lock still frees the account: it would stay taken until a restart.
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        held.remove(&self.key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine of the registry that has several accounts.
    fn claude() -> EngineChoice {
        EngineChoice::parse("claude").unwrap()
    }

    fn codex() -> EngineChoice {
        EngineChoice::parse("codex").unwrap()
    }

    #[test]
    fn an_engine_with_a_single_account_lists_none() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let opencode = EngineChoice::parse("opencode").unwrap();
        let refused = host.create_engine_account(opencode, "Travail").unwrap_err();
        assert_eq!(refused, "OpenCode has only one account");
        assert!(host.engine_accounts(opencode).is_err());
    }

    /// The same account id on Claude and Codex: two instances (`claude-travail-1`,
    /// `codex-travail-1`), each with its own lock.
    #[test]
    fn homonymous_accounts_of_two_engines_are_never_confused() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let id = AccountId::parse("travail-1").unwrap();
        for folder in ["claude-accounts/travail-1", "codex-accounts/travail-1"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        assert_eq!(login_key("claude", &id).unwrap(), "claude:claude-travail-1");
        assert_eq!(login_key("chatgpt", &id).unwrap(), "codex:codex-travail-1");
        assert_eq!(
            login_key("chatgpt", &AccountId::default()).unwrap(),
            "codex:codex"
        );
        assert!(login_key("gemini", &id).is_err());

        let claude_login = sign_in();
        let _claude = host.reserve_sign_in("claude", &id, &claude_login).unwrap();
        assert_eq!(host.provider_busy("chatgpt"), Ok(false));
        let codex_login = sign_in();
        let codex_held = host.reserve_sign_in("chatgpt", &id, &codex_login).unwrap();
        assert!(host.login_in_progress("chatgpt", &id).is_ok());
        drop(codex_held);
        assert!(host.login_in_progress("chatgpt", &id).is_err());
        assert!(host.login_in_progress("claude", &id).is_ok());
        if orcharness_kernel_sandbox::require().is_err() {
            return;
        }
        // Removing the Codex account neither waits for nor cancels the Claude sign-in.
        let mut removed = false;
        host.remove_engine_account_with(codex(), &id, Duration::from_millis(120), |_| {
            removed = true;
            Ok(())
        })
        .unwrap();
        assert!(removed && !claude_login.is_cancelled());
    }

    /// The guard of a removal: the sessions of that instance only, open ones only.
    #[test]
    fn a_session_holds_the_account_of_its_own_engine_only() {
        let id = AccountId::parse("travail-1").unwrap();
        let view = |engine: EngineChoice, state| TaskView {
            task_id: "t".into(),
            repo: "/r".into(),
            engine: engine.id(),
            account: Some(id.to_string()),
            instance: instance_of(engine, &id).to_string(),
            isolation: engine.isolation(),
            state,
            error: None,
        };
        let running = view(claude(), TaskState::Idle);
        assert!(works_on(&running, claude(), &id));
        assert!(!works_on(&running, codex(), &id));
        assert!(!works_on(&running, claude(), &AccountId::default()));
        assert!(!works_on(&view(claude(), TaskState::Closed), claude(), &id));
        assert!(works_on(&view(codex(), TaskState::Running), codex(), &id));
    }

    /// The CLI's login is its program's: never signed in, out or removed by orcharness,
    /// on any engine, before any lock or process.
    #[test]
    fn a_borrowed_login_is_never_signed_in_out_or_removed() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let cli = AccountId::cli();
        for engine in [claude(), codex()] {
            let refused = host.remove_engine_account(engine, &cli).unwrap_err();
            assert!(refused.contains("CLI account"), "{refused}");
            if orcharness_kernel_sandbox::require().is_err() {
                continue;
            }
            let refused = host.logout(engine.provider(), &cli).unwrap_err();
            assert!(refused.contains("CLI account"), "{refused}");
            let refused = host
                .login(engine.provider(), &cli, None, |_| {})
                .unwrap_err();
            assert!(refused.contains("CLI account"), "{refused}");
            assert_eq!(host.provider_busy(engine.provider()), Ok(false));
        }
    }

    #[test]
    fn a_machine_only_opens_the_sign_in_page_of_claude() {
        assert!(is_claude_sign_in(
            "https://claude.com/cai/oauth/authorize?code=true"
        ));
        assert!(is_claude_sign_in("https://claude.ai/oauth/authorize"));
        assert!(!is_claude_sign_in("https://claude.com.evil.example/oauth"));
        assert!(!is_claude_sign_in("http://claude.com/oauth"));
        assert!(!is_claude_sign_in("file:///etc/passwd"));
    }

    #[test]
    fn an_email_never_becomes_an_option() {
        assert_eq!(email(None), Ok(None));
        assert_eq!(email(Some("  ")), Ok(None));
        assert_eq!(
            email(Some(" kev@exemple.fr ")),
            Ok(Some("kev@exemple.fr".into()))
        );
        for bad in [
            "--console",
            "kev",
            "kev@local",
            "a b@c.fr",
            "@c.fr",
            "kev@.fr",
        ] {
            assert!(email(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn an_older_window_names_no_account_and_gets_the_default_one() {
        assert!(account_id(None).unwrap().is_default());
        assert_eq!(account_id(Some("cli")).unwrap(), AccountId::cli());
        assert!(account_id(Some("../claude-home")).is_err());
    }

    #[test]
    fn the_default_account_is_never_removed_and_a_gone_one_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        if orcharness_kernel_sandbox::require().is_err() {
            return;
        }
        assert!(host
            .remove_engine_account(claude(), &AccountId::default())
            .is_err());
        let gone = AccountId::parse("travail-1").unwrap();
        let error = host.remove_engine_account(claude(), &gone).unwrap_err();
        assert!(error.contains("another account"), "{error}");
        let created = host.create_engine_account(claude(), "Travail").unwrap();
        let renamed = host
            .rename_engine_account(claude(), &AccountId::parse(&created.id).unwrap(), "Équipe")
            .unwrap();
        assert_eq!(renamed.label.as_deref(), Some("Équipe"));
    }

    /// A host with one Claude account of its own, or `None` without a sandbox.
    fn host_with_account() -> Option<(tempfile::TempDir, HarnessHost, AccountId)> {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        orcharness_kernel_sandbox::require().ok()?;
        let created = host.create_engine_account(claude(), "Travail").unwrap();
        let id = AccountId::parse(&created.id).unwrap();
        Some((dir, host, id))
    }

    fn sign_in() -> Arc<accounts::Login> {
        Arc::new(accounts::Login::default())
    }

    /// The RPC of a machine run each call on its own thread: a sign-in may arrive
    /// between the checks of a removal and the removal itself. Played here inside
    /// that window, without a thread or a delay, and without running Claude Code.
    #[test]
    fn a_sign_in_arriving_during_a_removal_is_refused() {
        let Some((_dir, host, id)) = host_with_account() else {
            return;
        };
        let mut late = None;
        host.remove_engine_account_with(claude(), &id, SIGN_IN_STOP, |_| {
            late = Some(host.reserve_sign_in("claude", &id, &sign_in()).map(|_| ()));
            Ok(())
        })
        .unwrap();
        let late = late.expect("the removal did not happen");
        assert!(late.is_err(), "sign-in accepted during the removal");
        // Over: the account is free again.
        assert!(host.reserve_sign_in("claude", &id, &sign_in()).is_ok());
    }

    /// orcharness's copy of an engine is not removed while one of its provider's accounts is
    /// being signed in, out or removed: that operation runs its program.
    #[test]
    fn a_sign_in_holds_the_copy_of_its_engine() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let codex = EngineChoice::parse("codex").unwrap();
        assert_eq!(host.provider_busy("chatgpt"), Ok(false));
        let held = host
            .reserve_sign_in("chatgpt", &AccountId::default(), &sign_in())
            .unwrap();
        assert_eq!(host.provider_busy("chatgpt"), Ok(true));
        assert_eq!(host.provider_busy("claude"), Ok(false));
        let refused = host.remove_runtime(codex).unwrap_err();
        assert!(refused.contains("sign-in"), "{refused}");
        drop(held);
        assert_eq!(host.remove_runtime(codex), Ok(false));
    }

    #[test]
    fn a_sign_out_waits_for_the_sign_in_in_progress() {
        let Some((_dir, host, id)) = host_with_account() else {
            return;
        };
        let login = sign_in();
        let held = host.reserve_sign_in("claude", &id, &login).unwrap();
        let mut signed_out = false;
        let error = host
            .logout_with("claude", &id, |_, _| {
                signed_out = true;
                Ok(())
            })
            .unwrap_err();
        assert!(!signed_out, "sign-out started during the sign-in");
        assert!(error.contains("sign-in"), "{error}");
        assert!(
            !login.is_cancelled(),
            "a sign-out does not cancel the sign-in"
        );
        // The sign-in of another account is not held up.
        let other = AccountId::parse("perso-2").unwrap();
        assert!(host.reserve_sign_in("claude", &other, &sign_in()).is_ok());
        drop(held);
        host.logout_with("claude", &id, |_, _| Ok(())).unwrap();
    }

    /// An account just added whose browser page was left: its removal cancels the
    /// sign-in and deletes the folder only once that sign-in has let go of it.
    #[test]
    fn a_removal_cancels_the_sign_in_in_progress_and_waits_for_its_end() {
        let Some((_dir, host, id)) = host_with_account() else {
            return;
        };
        let login = sign_in();
        let signing_in = std::sync::atomic::AtomicBool::new(true);
        std::thread::scope(|scope| {
            let held = host.reserve_sign_in("claude", &id, &login).unwrap();
            // Plays `login_detached`: it sees the cancel at its next poll,
            // then waits for its process before its guard drops.
            scope.spawn(|| {
                while !login.is_cancelled() {
                    std::thread::sleep(Duration::from_millis(5));
                }
                std::thread::sleep(Duration::from_millis(30));
                signing_in.store(false, Ordering::SeqCst);
                drop(held);
            });
            let mut removed_after_sign_in = None;
            host.remove_engine_account_with(claude(), &id, SIGN_IN_STOP, |_| {
                removed_after_sign_in = Some(!signing_in.load(Ordering::SeqCst));
                Ok(())
            })
            .unwrap();
            assert_eq!(
                removed_after_sign_in,
                Some(true),
                "folder removed during the sign-in"
            );
        });
        assert!(login.is_cancelled());
    }

    #[test]
    fn a_sign_in_that_does_not_stop_keeps_its_account() {
        let Some((_dir, host, id)) = host_with_account() else {
            return;
        };
        let login = sign_in();
        let _held = host.reserve_sign_in("claude", &id, &login).unwrap();
        let mut removed = false;
        let error = host
            .remove_engine_account_with(claude(), &id, Duration::from_millis(120), |_| {
                removed = true;
                Ok(())
            })
            .unwrap_err();
        assert!(!removed, "account removed during the sign-in");
        assert!(error.contains("did not stop"), "{error}");
        assert!(login.is_cancelled());
    }

    #[test]
    fn nothing_else_runs_on_an_account_during_its_sign_out() {
        let Some((_dir, host, id)) = host_with_account() else {
            return;
        };
        let (mut late_sign_in, mut late_removal) = (None, None);
        host.logout_with("claude", &id, |_, _| {
            late_sign_in = Some(host.reserve_sign_in("claude", &id, &sign_in()).map(|_| ()));
            late_removal =
                Some(host.remove_engine_account_with(claude(), &id, SIGN_IN_STOP, |_| Ok(())));
            Ok(())
        })
        .unwrap();
        assert!(
            late_sign_in.unwrap().is_err(),
            "sign-in accepted during the sign-out"
        );
        assert!(
            late_removal.unwrap().is_err(),
            "removal accepted during the sign-out"
        );
    }
}
