//! A session on a provider instance: which one, checked ready, and what its engine
//! runs as (`engines::EngineIdentity`). The window names the instance (`instance` of
//! `harness_start` and `harness_resume`), or a client its account, which maps to
//! its instance ([`super::instance_of`]). An instance that is not ready is refused with
//! its reason, never replaced by another identity.
use super::model::{AuthMethod, Availability, Home, Instance, InstanceId};
use super::store::{self, Book};
use super::{availability, implicit, import};
use crate::engines::{AccountId, EngineChoice, EngineIdentity};
use crate::HarnessHost;
use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
use orcharness_kernel_core::{Harness, Task};
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

/// The instance a session runs on, as bound when it starts: no secret, its values are
/// read from the vault at every start of its engine ([`Bound::identity`]).
#[derive(Debug, Clone)]
pub struct Bound {
    /// Instance identifier recorded for the task's engine launch.
    pub id: InstanceId,
    /// The account it is in the engine's book; for an instance billed to the API, its
    /// own id, which no book holds: an older app reading the journal finds no such
    /// account and refuses, never running the task on the default subscription.
    pub account: AccountId,
    /// Provider settings resolved for this launch.
    pub entry: Instance,
    /// Its own home, for an instance that is not an account of the engine's book.
    pub home: Option<PathBuf>,
    /// The engine's main instance on its default account, named or not: it may run on
    /// the CLI's login while that account has none of its own
    /// (`EngineIdentity::cli_fallback`).
    pub cli_fallback: bool,
}

impl Bound {
    /// Billed to the API: its own home and key, no subscription.
    pub fn api_key(&self) -> bool {
        self.entry.auth == AuthMethod::ApiKey
    }

    /// What its engine runs as, its secret values read from the vault now, and those
    /// values, for the masking of the task ([`mask`]). An instance without secrets
    /// reads nothing.
    pub fn identity(
        &self,
        data_dir: &Path,
    ) -> Result<(EngineIdentity, Vec<(String, SecretValue)>), String> {
        if !self.entry.enabled {
            return Err(format!("instance {} disabled", self.id));
        }
        // Switched off since the session was bound: refused at its engine's next start.
        if let Some(refused) = EngineChoice::parse_on(&self.entry.driver, data_dir)
            .ok()
            .and_then(|driver| super::drivers::refusal(data_dir, driver))
        {
            return Err(refused);
        }
        let resolved = if self.entry.environment.is_empty() {
            Vec::new()
        } else {
            super::resolve_env(data_dir, &self.entry)
                .map_err(|reason| format!("instance {} : {reason}", self.id))?
        };
        // Under the engine's own names: Claude Code reads OpenRouter's key as its token.
        let api = match self.entry.auth {
            AuthMethod::ApiKey => {
                let engine = EngineChoice::parse_on(&self.entry.driver, data_dir)?;
                super::endpoint::of(engine, &self.entry)?
            }
            _ => None,
        };
        let secret_env = resolved
            .iter()
            .map(|(name, value)| {
                let name = match api {
                    Some(api) if *name == api.variable => api.engine_variable.to_owned(),
                    _ => name.clone(),
                };
                (name, value.clone())
            })
            .collect();
        let identity = EngineIdentity {
            account: self.account.clone(),
            home: self.home.clone(),
            secret_env: SecretEnv::new(secret_env),
            endpoint: api.map(|api| api.endpoint),
            cli_fallback: self.cli_fallback,
        };
        Ok((identity, resolved))
    }
}

/// Makes the secret values of `bound` known to the harness for `task`, before its
/// engine starts: at every opening and every restart of the engine. Nothing to do for
/// an instance without secrets.
pub fn mask(
    harness: &Harness,
    task: &mut Task,
    bound: &Bound,
    resolved: &[(String, SecretValue)],
) -> Result<(), String> {
    if resolved.is_empty() {
        return Ok(());
    }
    super::mask_for_task(harness, task, &bound.entry, resolved)
}

/// The entry of `id` for `engine`: in the book, else one of its implicit instances.
/// A removed id, an unknown one, an entry this build cannot read or one of another
/// driver is refused.
pub(super) fn entry_of(
    book: &Book,
    engine: EngineChoice,
    id: &InstanceId,
) -> Result<Instance, String> {
    let entry = match book.get(id) {
        Some(entry) => entry?,
        None => match implicit(engine).into_iter().find(|(i, _)| i == id) {
            Some((_, entry)) => entry,
            None if book.removed.contains(id.as_str()) => {
                return Err(format!("instance {id} was removed"))
            }
            None => return Err(format!("instance {id} unknown on this machine")),
        },
    };
    if entry.driver != engine.id() {
        return Err(format!(
            "instance {id} is not an instance of {}",
            engine.name()
        ));
    }
    Ok(entry)
}

/// Refused unless sessions may start on it, with its reason.
pub(super) fn require_ready(
    data_dir: &Path,
    engine: EngineChoice,
    id: &InstanceId,
    entry: &Instance,
) -> Result<(), String> {
    // A driver switched off on the machine (`drivers`): none of its instances starts.
    if let Some(refused) = super::drivers::refusal(data_dir, engine) {
        return Err(refused);
    }
    let default = *id == InstanceId::default_of(engine.id());
    match availability(data_dir, engine, default, entry) {
        Availability::Ready => Ok(()),
        Availability::Disabled => Err(format!("instance {id} disabled")),
        Availability::Unavailable(reason) => Err(format!("instance {id} unavailable: {reason}")),
    }
}

/// What a ready instance runs as, in the engine's book or in its own home.
pub(super) fn bind_entry(
    data_dir: &Path,
    engine: EngineChoice,
    id: InstanceId,
    entry: Instance,
) -> Result<Bound, String> {
    require_ready(data_dir, engine, &id, &entry)?;
    let (account, home) = if entry.auth == AuthMethod::ApiKey {
        let home = entry
            .home
            .managed_dir(data_dir)?
            .ok_or("an \"API key\" instance has its own folder")?;
        let account = AccountId::parse(id.as_str()).map_err(|e| e.to_string())?;
        (account, Some(home))
    } else if entry.home == Home::Borrowed {
        (AccountId::parse("cli").map_err(|e| e.to_string())?, None)
    } else if let Some(legacy) = &entry.legacy_account {
        (AccountId::parse(legacy).map_err(|e| e.to_string())?, None)
    } else if id == InstanceId::default_of(engine.id()) {
        (AccountId::default(), None)
    } else {
        return Err(format!(
            "instance {id}: this connection method does not start a session yet"
        ));
    };
    if home.is_none() {
        engine.require_account(data_dir, &account)?;
    }
    // As Codex's default account does: the main instance, whether the window named it
    // or not, borrows the CLI's login while its own folder has none (its own login always
    // comes first, `ClaudeConfig::on_cli_login`). Any other instance never does.
    let cli_fallback =
        id == InstanceId::default_of(engine.id()) && account.is_default() && home.is_none();
    Ok(Bound {
        id,
        account,
        entry,
        home,
        cli_fallback,
    })
}

/// The default instance of `engine` on the machine of `data_dir`, for an agent of a
/// task (a worker) on another engine than its own. Read without the import: a default
/// instance needs no entry.
pub fn bind_default(data_dir: &Path, engine: EngineChoice) -> Result<Bound, String> {
    let book = store::load(data_dir)?;
    let id = InstanceId::default_of(engine.id());
    let entry = entry_of(&book, engine, &id)?;
    bind_entry(data_dir, engine, id, entry)
}

impl HarnessHost {
    /// The book of this machine, up to date with its account folders, under the lock
    /// that keeps one read or change of it at a time.
    pub(super) fn book(&self) -> Result<(MutexGuard<'_, ()>, Book), String> {
        let ready = self.ready_ref()?;
        let held = ready.providers.lock().map_err(|e| e.to_string())?;
        let mut book = store::load(&ready.data_dir)?;
        if import(&ready.data_dir, &mut book)? {
            store::save(&ready.data_dir, &book)?;
        }
        Ok((held, book))
    }

    /// The instance a session of `engine` runs on: `instance` when the window names
    /// one, else the instance of `account`. Refused when it is not ready, with its
    /// reason, or when it is not one of `engine`.
    pub fn bind_instance(
        &self,
        engine: EngineChoice,
        instance: Option<&InstanceId>,
        account: &AccountId,
    ) -> Result<Bound, String> {
        let data_dir = self.ready_ref()?.data_dir.clone();
        let id = instance
            .cloned()
            .unwrap_or_else(|| super::instance_of(engine, account));
        let (_held, book) = self.book()?;
        let entry = entry_of(&book, engine, &id)?;
        bind_entry(&data_dir, engine, id, entry)
    }

    pub(crate) fn bind_instance_read_only(
        &self,
        engine: EngineChoice,
        instance: Option<&InstanceId>,
        account: &AccountId,
    ) -> Result<Bound, String> {
        let ready = self.ready_ref()?;
        let _held = ready.providers.lock().map_err(|error| error.to_string())?;
        let book = store::load(&ready.data_dir)?;
        let id = instance
            .cloned()
            .unwrap_or_else(|| super::instance_of(engine, account));
        let entry = entry_of(&book, engine, &id)?;
        bind_entry(&ready.data_dir, engine, id, entry)
    }

    /// The catalog of `engine` on `instance`: an instance billed to the API lists it
    /// with its key, read from the vault now. Refused when it is not ready.
    pub fn instance_models(
        &self,
        engine: EngineChoice,
        instance: &InstanceId,
    ) -> Result<Vec<orcharness_kernel_core::engine::ModelInfo>, String> {
        self.may_ask(engine)?;
        let data_dir = self.ready_ref()?.data_dir.clone();
        let bound = self.bind_instance(engine, Some(instance), &AccountId::default())?;
        let (identity, _resolved) = bound.identity(&data_dir)?;
        if identity.endpoint != Some(super::Endpoint::Openrouter) {
            return crate::engines::models(engine, &identity, &data_dir);
        }
        // Codex lists no OpenRouter model of its own: the cached public catalog.
        // Claude Code lists its own, whose aliases the gateway maps.
        if engine.id() == "codex" {
            return super::openrouter::codex_models(&data_dir);
        }
        crate::engines::models(engine, &identity, &data_dir).map(super::openrouter::claude_aliases)
    }

    /// The account view of `instance` of the engine of `provider`: that of its account
    /// for an instance on a subscription (the borrowed login, the default one, an
    /// account of the book); for one billed to the API, its key and no quotas.
    pub fn instance_account(
        &self,
        provider: &str,
        instance: &InstanceId,
    ) -> Result<crate::accounts::AccountView, String> {
        let engine = EngineChoice::of_provider(provider)
            .or_else(|| {
                let ready = self.ready_ref().ok()?;
                EngineChoice::of_provider_on(provider, &ready.data_dir)
            })
            .ok_or_else(|| format!("unknown provider: {provider}"))?;
        let data_dir = self.ready_ref()?.data_dir.clone();
        let entry = {
            let (_held, book) = self.book()?;
            entry_of(&book, engine, instance)?
        };
        if entry.auth == AuthMethod::ApiKey {
            let program = engine.program(&data_dir);
            let mut view =
                crate::accounts::api_key(engine.provider(), instance.as_str(), program.as_ref());
            if let Err(reason) = require_ready(&data_dir, engine, instance, &entry) {
                view.connected = false;
                view.error = Some(reason);
                return Ok(view);
            }
            let openrouter = super::endpoint::of(engine, &entry)?
                .is_some_and(|api| api.endpoint == super::Endpoint::Openrouter);
            if openrouter {
                view.plan = Some(super::openrouter::PLAN.to_owned());
                let read = super::resolve_env(&data_dir, &entry).and_then(|resolved| {
                    let (_, key) = resolved
                        .first()
                        .ok_or("key missing from the machine's vault")?;
                    super::openrouter::key_note(key)
                });
                match read {
                    Ok(note) => view.note = Some(note),
                    Err(reason) => {
                        view.connected = !reason.contains("refused");
                        view.error = Some(reason);
                    }
                }
            }
            return Ok(view);
        }
        let account = if entry.home == Home::Borrowed {
            AccountId::parse(super::model::BORROWED_SUFFIX).map_err(|e| e.to_string())?
        } else if let Some(legacy) = &entry.legacy_account {
            AccountId::parse(legacy).map_err(|e| e.to_string())?
        } else {
            AccountId::default()
        };
        self.account(provider, &account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{AuthMethod, InstanceAdd, InstanceUpdate, Vault};

    const KEY: &str = "sk-ant-api03-launch-0123456789abcdef";

    fn host_with_key() -> (tempfile::TempDir, HarnessHost, InstanceId) {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let view = host
            .add_provider_instance(InstanceAdd {
                driver: "claude".into(),
                label: "Clé".into(),
                auth: AuthMethod::ApiKey,
                endpoint: None,
                api_key: Some(KEY.into()),
            })
            .unwrap();
        (dir, host, view.id)
    }

    fn claude() -> EngineChoice {
        EngineChoice::parse("claude").unwrap()
    }

    /// The main instance on the default account may run on the CLI's login, down to the
    /// configuration its engine starts with, whether the window named it (as it always
    /// does), a client named its account or nothing was named (a sub-agent on another
    /// engine). Another account's instance, an API key or an OpenRouter gateway never does.
    #[test]
    fn only_the_main_instance_named_or_not_falls_back_on_the_cli_login() {
        let (dir, host, key) = host_with_key();
        let on_cli = |bound: &Bound| {
            let (identity, _) = bound.identity(dir.path()).unwrap();
            let config = crate::engines::claude_identity_config(dir.path(), &identity).unwrap();
            assert_eq!(identity.cli_fallback, config.cli_fallback.is_some());
            config.on_cli_login().is_some()
        };
        let named = host
            .bind_instance(
                claude(),
                Some(&InstanceId::default_of("claude")),
                &AccountId::default(),
            )
            .unwrap();
        let by_account = host
            .bind_instance(claude(), None, &AccountId::default())
            .unwrap();
        let unnamed = bind_default(dir.path(), claude()).unwrap();
        assert!(on_cli(&named) && on_cli(&by_account) && on_cli(&unnamed));

        let work =
            orcharness_kernel_engine_claude::accounts::create(dir.path(), "Travail").unwrap();
        let work = AccountId::parse(&work.id).unwrap();
        let other = host
            .bind_instance(
                claude(),
                Some(&crate::providers::instance_of(claude(), &work)),
                &AccountId::default(),
            )
            .unwrap();
        assert_eq!(other.account, work);
        let by_other_account = host.bind_instance(claude(), None, &work).unwrap();
        let api_key = host
            .bind_instance(claude(), Some(&key), &AccountId::default())
            .unwrap();
        let openrouter = host
            .add_provider_instance(InstanceAdd {
                driver: "claude".into(),
                label: "OpenRouter".into(),
                auth: AuthMethod::ApiKey,
                endpoint: Some(crate::providers::Endpoint::Openrouter),
                api_key: Some("sk-or-v1-launch-0123456789abcdef".into()),
            })
            .unwrap()
            .id;
        let gateway = host
            .bind_instance(claude(), Some(&openrouter), &AccountId::default())
            .unwrap();
        for bound in [other, by_other_account, api_key, gateway] {
            assert!(!on_cli(&bound), "{}", bound.id);
        }
    }

    #[test]
    fn an_api_key_instance_runs_in_its_own_home_with_its_key() {
        let (dir, host, id) = host_with_key();
        let bound = host
            .bind_instance(claude(), Some(&id), &AccountId::default())
            .unwrap();
        assert!(bound.api_key());
        assert_eq!(
            bound.account.as_str(),
            id.as_str(),
            "no account of the book"
        );
        assert_eq!(
            bound.home.as_deref(),
            Some(dir.path().join("instances").join(id.as_str()).as_path())
        );
        let (identity, resolved) = bound.identity(dir.path()).unwrap();
        assert_eq!(identity.secret_env.names(), ["ANTHROPIC_API_KEY"]);
        assert_eq!(resolved[0].1.expose(), KEY);
        // Nothing of the key in what is printed.
        assert!(!format!("{bound:?} {identity:?} {resolved:?}").contains(KEY));
        // Not an instance of Codex.
        let codex = EngineChoice::parse("codex").unwrap();
        let refused = host
            .bind_instance(codex, Some(&id), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("Codex"), "{refused}");
    }

    /// An OpenRouter key stays ready while its driver is switched off on the machine,
    /// but nothing starts on it until the driver is switched on again.
    #[test]
    fn an_instance_of_a_driver_switched_off_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let openrouter = EngineChoice::parse("openrouter").unwrap();
        let id = host
            .add_provider_instance(InstanceAdd {
                driver: "openrouter".into(),
                label: "Clé".into(),
                auth: AuthMethod::ApiKey,
                endpoint: None,
                api_key: Some("sk-or-v1-launch-0123456789abcdef".into()),
            })
            .unwrap()
            .id;
        host.driver_enable("openrouter", false).unwrap();
        let refused = host
            .bind_instance(openrouter, Some(&id), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("OpenRouter disabled"), "{refused}");
        host.driver_enable("openrouter", true).unwrap();
        let bound = host
            .bind_instance(openrouter, Some(&id), &AccountId::default())
            .unwrap();
        // Switched off while a session runs on it: its engine's next start is refused.
        host.driver_enable("openrouter", false).unwrap();
        let refused = bound.identity(dir.path()).unwrap_err();
        assert!(refused.contains("OpenRouter disabled"), "{refused}");
    }

    /// An instance that is not ready is refused with its reason, never replaced.
    #[test]
    fn an_instance_that_is_not_ready_is_refused_with_its_reason() {
        let (dir, host, id) = host_with_key();
        host.update_provider_instance(InstanceUpdate {
            instance: id.to_string(),
            label: None,
            enabled: Some(false),
            api_key: None,
        })
        .unwrap();
        let refused = host
            .bind_instance(claude(), Some(&id), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("disabled"), "{refused}");
        host.update_provider_instance(InstanceUpdate {
            instance: id.to_string(),
            label: None,
            enabled: Some(true),
            api_key: None,
        })
        .unwrap();
        let reference = crate::providers::reference_for(&id, "ANTHROPIC_API_KEY").unwrap();
        Vault::for_machine(dir.path()).remove(&reference).unwrap();
        let refused = host
            .bind_instance(claude(), Some(&id), &AccountId::default())
            .unwrap_err();
        assert!(
            refused.contains("unavailable")
                && refused.contains("key missing from the machine's vault"),
            "{refused}"
        );
        let gone = InstanceId::parse("claude-absente").unwrap();
        let refused = host
            .bind_instance(claude(), Some(&gone), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("unknown"), "{refused}");
        // A session start says it before anything is made.
        if orcharness_kernel_sandbox::require().is_ok() {
            let repo = dir.path().join("project");
            std::fs::create_dir_all(&repo).unwrap();
            let refused = host
                .start(
                    "desk-key-1".into(),
                    &repo,
                    claude(),
                    AccountId::default(),
                    Some(id.clone()),
                    crate::workspace::Placement::Folder,
                    Default::default(),
                    crate::attachments::Turn {
                        runtime: None,
                        review: None,
                        request_review: false,
                        unattended: false,
                        attended: false,
                        output_schema: None,
                        limits: Default::default(),
                        consigne: "x".into(),
                        attachments: Vec::new(),
                        images: Vec::new(),
                        model: None,
                        permission_mode: None,
                    },
                    false,
                )
                .unwrap_err();
            assert!(
                refused.contains("key missing from the machine's vault"),
                "{refused}"
            );
            assert!(host.sessions().unwrap().is_empty());
        }
    }

    /// A client that names an account gets its instance.
    #[test]
    fn an_account_binds_to_its_own_instance() {
        let (_dir, host, _) = host_with_key();
        let bound = host
            .bind_instance(claude(), None, &AccountId::default())
            .unwrap();
        assert_eq!(bound.id.as_str(), "claude");
        assert!(bound.home.is_none() && bound.account.is_default());
        let gone = AccountId::parse("travail-1").unwrap();
        assert!(host.bind_instance(claude(), None, &gone).is_err());
    }

    /// An OpenRouter instance: its key under the engine's own name, its endpoint said.
    #[test]
    fn an_openrouter_instance_gives_its_key_under_the_engine_s_name() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        let key = "sk-or-v1-launch-0123456789";
        for (driver, engine_variable) in [
            ("claude", "ANTHROPIC_AUTH_TOKEN"),
            ("codex", "OPENROUTER_API_KEY"),
        ] {
            let view = host
                .add_provider_instance(InstanceAdd {
                    driver: driver.into(),
                    label: "OpenRouter".into(),
                    auth: AuthMethod::ApiKey,
                    endpoint: Some(crate::providers::Endpoint::Openrouter),
                    api_key: Some(key.into()),
                })
                .unwrap();
            assert_eq!(view.id.as_str(), format!("{driver}-openrouter"));
            assert_eq!(view.endpoint, Some(crate::providers::Endpoint::Openrouter));
            let shown = serde_json::to_value(&view).unwrap();
            assert_eq!(shown["endpoint"], "openrouter");
            assert!(!shown.to_string().contains(key));
            let engine = EngineChoice::parse(driver).unwrap();
            let bound = host
                .bind_instance(engine, Some(&view.id), &AccountId::default())
                .unwrap();
            let (identity, resolved) = bound.identity(dir.path()).unwrap();
            assert_eq!(identity.secret_env.names(), [engine_variable]);
            assert_eq!(
                identity.endpoint,
                Some(crate::providers::Endpoint::Openrouter)
            );
            // Masked under the instance's own variable, the one the window names.
            assert_eq!(resolved[0].0, "OPENROUTER_API_KEY");
            assert!(!format!("{identity:?}").contains(key));
        }
        // Claude does not reach OpenAI's API; the direct one is the default.
        let refused = host
            .add_provider_instance(InstanceAdd {
                driver: "claude".into(),
                label: "OpenAI".into(),
                auth: AuthMethod::ApiKey,
                endpoint: Some(crate::providers::Endpoint::Openai),
                api_key: Some(key.into()),
            })
            .unwrap_err();
        assert!(!refused.contains(key), "{refused}");
        let direct = host
            .add_provider_instance(InstanceAdd {
                driver: "codex".into(),
                label: "Direct".into(),
                auth: AuthMethod::ApiKey,
                endpoint: None,
                api_key: Some(key.into()),
            })
            .unwrap();
        assert_eq!(direct.endpoint, Some(crate::providers::Endpoint::Openai));
        let views = host.provider_instances().unwrap();
        let default = views.iter().find(|v| v.id.as_str() == "claude").unwrap();
        assert_eq!(
            serde_json::to_value(default).unwrap()["endpoint"],
            serde_json::Value::Null
        );
    }

    /// An address written in the book by hand makes the instance unavailable.
    #[test]
    fn an_entry_naming_its_own_address_is_unavailable() {
        let (dir, host, id) = host_with_key();
        let path = dir.path().join("providers.json");
        let mut book: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        book["instances"][id.as_str()]["baseUrl"] =
            serde_json::json!("https://elsewhere.example/v1");
        std::fs::write(&path, book.to_string()).unwrap();
        let refused = host
            .bind_instance(claude(), Some(&id), &AccountId::default())
            .unwrap_err();
        assert!(refused.contains("address"), "{refused}");
    }
}
