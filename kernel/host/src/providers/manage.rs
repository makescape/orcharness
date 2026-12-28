//! The window creates, changes and removes instances (`harness_provider_instance_add`,
//! `_update`, `_remove`). An instance on a subscription is still an account of its
//! driver's book, made, renamed and removed by the account calls, which the book then
//! imports. An instance billed to the API is the book's own: its home `instances/<id>/`
//! and its key in the machine's vault, under a reference the book keeps.
//!
//! A key is never sent back, logged, journaled or put in an error. A failure never
//! leaves a key in the vault without the entry that names it: an entry is written only
//! once its key is in the vault, and a key is taken out first when removing.
use super::launch::entry_of;
use super::model::{AuthMethod, EnvVar, Home, Instance, InstanceId, InstanceView};
use super::store::{self, Book};
use super::{implicit, reference_for, view, Vault};
use crate::engines::{AccountId, EngineChoice};
use crate::hub::TaskState;
use crate::HarnessHost;
use orcharness_kernel_core::engine_env::SecretValue;
use std::path::Path;

/// The folder of the instances' own homes, in the data directory.
pub const HOMES: &str = "instances";
/// An API key is a few hundred bytes.
const MAX_KEY: usize = 512;
const MAX_LABEL: usize = 64;

pub use orcharness_rpc::providers::{InstanceAdd, InstanceUpdate};

fn label(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.chars().count() > MAX_LABEL || value.chars().any(char::is_control)
    {
        return Err(format!(
            "invalid instance name: 1 to {MAX_LABEL} characters, on one line"
        ));
    }
    Ok(value.to_owned())
}

/// A key as typed or pasted: trimmed, on one line, 512 bytes at most. The error never
/// holds it.
fn api_key(value: Option<&str>) -> Result<SecretValue, String> {
    let value = value.map(str::trim).unwrap_or_default();
    if value.is_empty() {
        return Err("API key missing".into());
    }
    if value.len() > MAX_KEY {
        return Err(format!("API key over {MAX_KEY} bytes"));
    }
    if value.chars().any(char::is_control) {
        return Err("the API key holds a control character (a line break?)".into());
    }
    Ok(SecretValue::new(value.to_owned()))
}

/// Readable part of a new id, from its label: lowercase ASCII letters and digits
/// separated by `-`, 20 bytes at most.
fn slug(label: &str) -> String {
    let mut slug = String::new();
    for c in label.chars().flat_map(char::to_lowercase).map(unaccented) {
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
    if slug.is_empty() || slug == super::model::BORROWED_SUFFIX {
        "cle".to_owned()
    } else {
        slug.to_owned()
    }
}

/// The letter for French accented characters, for a readable id (« Clé » gives `cle`).
fn unaccented(c: char) -> char {
    match c {
        'à' | 'â' | 'ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'î' | 'ï' => 'i',
        'ô' | 'ö' => 'o',
        'ù' | 'û' | 'ü' => 'u',
        'ç' => 'c',
        'ÿ' => 'y',
        other => other,
    }
}

/// A new id for `engine` from `label`: `<driver>-<slug>`, then `-2`, `-3`… past one
/// listed, implicit or removed (an id is never given again), or whose home exists.
fn fresh_id(
    data_dir: &Path,
    book: &Book,
    engine: EngineChoice,
    label: &str,
) -> Result<InstanceId, String> {
    let base = format!("{}-{}", engine.id(), slug(label));
    let implicit: Vec<InstanceId> = implicit(engine).into_iter().map(|(id, _)| id).collect();
    for n in 1..1000 {
        let candidate = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let id = InstanceId::parse(&candidate)?;
        let taken = book.instances.contains_key(id.as_str())
            || book.removed.contains(id.as_str())
            || implicit.contains(&id)
            || data_dir.join(HOMES).join(id.as_str()).exists();
        if !taken {
            return Ok(id);
        }
    }
    Err("no free identifier for this instance".into())
}

/// The driver an instance belongs to, from its entry or its implicit id.
fn driver_of(data_dir: &Path, book: &Book, id: &InstanceId) -> Result<EngineChoice, String> {
    if let Some(entry) = book.get(id) {
        return EngineChoice::parse_on(&entry?.driver, data_dir);
    }
    EngineChoice::all()
        .find(|engine| implicit(*engine).iter().any(|(i, _)| i == id))
        .ok_or_else(|| match book.removed.contains(id.as_str()) {
            true => format!("instance {id} was removed"),
            false => format!("instance {id} unknown on this machine"),
        })
}

/// Its own home, made private (0700). Fails if it exists: two creations never share one.
fn make_home(data_dir: &Path, id: &InstanceId) -> Result<String, String> {
    let root = data_dir.join(HOMES);
    std::fs::create_dir_all(&root).map_err(|e| format!("{} : {e}", root.display()))?;
    orcharness_kernel_platform::restrict_dir(&root).map_err(|e| e.to_string())?;
    let home = root.join(id.as_str());
    std::fs::create_dir(&home).map_err(|e| format!("{} : {e}", home.display()))?;
    orcharness_kernel_platform::restrict_dir(&home).map_err(|e| e.to_string())?;
    Ok(format!("{HOMES}/{id}"))
}

impl HarnessHost {
    /// Identify an instance from a journal that predates its first engine event.
    /// A removed, unknown or contradictory identity cannot justify switching accounts.
    pub(crate) fn journaled_instance_engine(
        &self,
        id: &InstanceId,
    ) -> Result<EngineChoice, String> {
        let ready = self.ready_ref()?;
        let (_held, book) = self.book()?;
        if book.removed.contains(id.as_str()) {
            return Err(format!("instance {id} was removed"));
        }
        let driver = driver_of(&ready.data_dir, &book, id)?;
        if EngineChoice::all().any(|other| {
            other.id() != driver.id() && implicit(other).iter().any(|(implicit, _)| implicit == id)
        }) {
            return Err(format!("instance {id} has an ambiguous engine"));
        }
        Ok(driver)
    }

    /// A new instance. On a subscription: a new account of the driver's book, signed in
    /// afterwards by `harness_login` with its `legacyAccount`. With an API key: its own
    /// home and its key in the vault, ready at once.
    pub fn add_provider_instance(&self, add: InstanceAdd) -> Result<InstanceView, String> {
        let engine = EngineChoice::parse(&add.driver)?;
        let name = label(&add.label)?;
        if !engine.instances().auth.contains(&add.auth) {
            return Err(format!(
                "{} does not support this connection method",
                engine.name()
            ));
        }
        match add.auth {
            AuthMethod::Subscription => {
                if add.api_key.is_some() || add.endpoint.is_some() {
                    return Err("an API key does not go with a subscription".into());
                }
                let account = self.create_engine_account(engine, &name)?;
                self.provider_instances()?
                    .into_iter()
                    .find(|view| {
                        view.driver == engine.id()
                            && view.legacy_account.as_deref() == Some(account.id.as_str())
                    })
                    .ok_or_else(|| {
                        format!(
                            "account {} created, but its instance cannot be found",
                            account.id
                        )
                    })
            }
            AuthMethod::ApiKey => {
                let api = super::endpoint::find(engine, add.endpoint)?;
                let key = api_key(add.api_key.as_deref())?;
                self.add_api_key_instance(
                    engine,
                    name,
                    (api.variable, Some(api.endpoint)),
                    None,
                    &key,
                )
            }
            AuthMethod::AgentProviders => Err(format!(
                "the providers of {} sign in from its terminal",
                engine.name()
            )),
        }
    }

    /// A new instance of the OpenAI-compatible driver (flag `providers.declarative`):
    /// its HTTPS address and models as the entry writes them, its key in the vault.
    /// Checked by the driver's own rule before anything is kept, so what the window
    /// adds is an entry the driver takes; `models` absent asks the endpoint for them.
    pub fn add_provider_endpoint(
        &self,
        add: orcharness_rpc::modules::EndpointAdd,
    ) -> Result<InstanceView, String> {
        let data_dir = self.ready_ref()?.data_dir.clone();
        super::declarative::flag_on(&data_dir)?;
        let engine = self.engine_named(super::declarative::DRIVER)?;
        let name = label(&add.label)?;
        let key = api_key(Some(&add.api_key))?;
        let models = match &add.models {
            None => serde_json::Value::String(super::declarative::DISCOVER.to_owned()),
            Some(models) => serde_json::to_value(models).map_err(|e| e.to_string())?,
        };
        let declared = (
            serde_json::Value::String(add.base_url.trim().to_owned()),
            models,
        );
        self.add_api_key_instance(
            engine,
            name,
            (super::declarative::KEY_VAR, None),
            Some(declared),
            &key,
        )
    }

    /// `declared`: the address and the models of a declarative instance.
    fn add_api_key_instance(
        &self,
        engine: EngineChoice,
        name: String,
        (var, endpoint): (&str, Option<super::Endpoint>),
        declared: Option<(serde_json::Value, serde_json::Value)>,
        key: &SecretValue,
    ) -> Result<InstanceView, String> {
        let data_dir = self.ready_ref()?.data_dir.clone();
        let (base_url, protocol, models) = match declared {
            Some((base_url, models)) => (
                Some(base_url),
                Some(super::declarative::PROTOCOL.to_owned()),
                Some(models),
            ),
            None => (None, None, None),
        };
        if base_url.is_some() {
            // Before a home or a key exists: an address or models the driver refuses
            // leave nothing behind.
            super::declarative::check(&Instance {
                driver: engine.id().to_owned(),
                label: Some(name.clone()),
                home: Home::Managed(String::new()),
                auth: AuthMethod::ApiKey,
                environment: Vec::new(),
                enabled: true,
                created_at_ms: None,
                legacy_account: None,
                endpoint: None,
                base_url: base_url.clone(),
                protocol: protocol.clone(),
                models: models.clone(),
            })?;
        }
        let (_held, mut book) = self.book()?;
        let id = fresh_id(&data_dir, &book, engine, &name)?;
        let home = make_home(&data_dir, &id)?;
        let erase_home = || {
            let _ = std::fs::remove_dir_all(data_dir.join(HOMES).join(id.as_str()));
        };
        let reference = reference_for(&id, var)?;
        let vault = Vault::for_machine(&data_dir);
        if let Err(error) = vault.put(&reference, key) {
            erase_home();
            return Err(error);
        }
        let entry = Instance {
            driver: engine.id().to_owned(),
            label: Some(name),
            home: Home::Managed(home),
            auth: AuthMethod::ApiKey,
            environment: vec![EnvVar {
                name: var.to_owned(),
                value: None,
                secret: Some(reference.clone()),
            }],
            enabled: true,
            created_at_ms: Some(super::now_ms()),
            legacy_account: None,
            endpoint,
            base_url,
            protocol,
            models,
        };
        let saved = book
            .put(&id, &entry)
            .and_then(|()| store::save(&data_dir, &book));
        if let Err(error) = saved {
            // No key without the entry that names it.
            let taken_out = vault.remove(&reference);
            erase_home();
            return Err(match taken_out {
                Ok(_) => format!("instance not saved: {error}"),
                Err(left) => format!(
                    "instance not saved: {error}; its key stays in the vault ({reference}): {left}"
                ),
            });
        }
        Ok(view(&data_dir, engine, id, Ok(entry)))
    }

    /// Changes its name, whether sessions may start on it, or its key. A default or
    /// borrowed instance keeps no key; an account's name goes through its book.
    pub fn update_provider_instance(&self, update: InstanceUpdate) -> Result<InstanceView, String> {
        let data_dir = self.ready_ref()?.data_dir.clone();
        let id = InstanceId::parse(&update.instance)?;
        let name = update.label.as_deref().map(label).transpose()?;
        let key = update
            .api_key
            .as_deref()
            .map(|value| api_key(Some(value)))
            .transpose()?;
        let (engine, entry) = {
            let (_held, book) = self.book()?;
            let engine = driver_of(&data_dir, &book, &id)?;
            (engine, entry_of(&book, engine, &id)?)
        };
        let implicit = implicit(engine).iter().any(|(i, _)| *i == id);
        if key.is_some() && entry.auth != AuthMethod::ApiKey {
            return Err(format!("instance {id} has no API key"));
        }
        // An account's name lives in its folder; the book follows it at the next read.
        if let (Some(name), Some(account), false) = (&name, &entry.legacy_account, implicit) {
            let account = AccountId::parse(account).map_err(|e| e.to_string())?;
            self.rename_engine_account(engine, &account, name)?;
        }
        let (_held, mut book) = self.book()?;
        let mut entry = entry_of(&book, engine, &id)?;
        if let Some(key) = &key {
            // Replaced under the same reference: the entry stays as it is.
            let reference = entry
                .environment
                .iter()
                .find_map(|var| var.secret.clone())
                .ok_or_else(|| format!("instance {id} names no key"))?;
            Vault::for_machine(&data_dir).put(&reference, key)?;
        }
        let mut changed = false;
        if let Some(name) = name {
            if entry.legacy_account.is_none() || implicit {
                entry.label = Some(name);
                changed = true;
            }
        }
        if let Some(enabled) = update.enabled {
            entry.enabled = enabled;
            changed = true;
        }
        if changed {
            book.put(&id, &entry)?;
            store::save(&data_dir, &book)?;
        }
        Ok(view(&data_dir, engine, id, Ok(entry)))
    }

    /// Removes it. Never a default or borrowed instance. An account goes through its
    /// book (a sign-in in progress is cancelled and waited for). Any other: refused
    /// while a session works on it, then its key taken out of the vault, its home
    /// erased, its id kept from being given again, in that order: a failure leaves the
    /// entry listed, and removing it again goes on from where it stopped.
    pub fn remove_provider_instance(&self, instance: &str) -> Result<(), String> {
        let data_dir = self.ready_ref()?.data_dir.clone();
        let id = InstanceId::parse(instance)?;
        let (engine, entry) = {
            let (_held, book) = self.book()?;
            let engine = driver_of(&data_dir, &book, &id)?;
            (engine, entry_of(&book, engine, &id)?)
        };
        if implicit(engine).iter().any(|(i, _)| *i == id) {
            return Err(match entry.home {
                Home::Borrowed => {
                    "the CLI account belongs to its program: orcharness does not remove it".into()
                }
                Home::Managed(_) => format!(
                    "the default instance of {} cannot be removed: disable it",
                    engine.name()
                ),
            });
        }
        if let Some(account) = &entry.legacy_account {
            let account = AccountId::parse(account).map_err(|e| e.to_string())?;
            self.remove_engine_account(engine, &account)?;
            super::identity::remember(&data_dir, &id, None);
            return Ok(());
        }
        // Sessions first, then the book: the order of a session's start.
        let sessions = self.sessions()?;
        let users = sessions
            .values()
            .map(|session| session.view())
            .filter(|view| {
                view.instance == id.as_str()
                    && !matches!(view.state, TaskState::Closed | TaskState::Failed)
            })
            .count();
        if users > 0 {
            return Err(format!(
                "{users} session(s) working with this instance: close them or move them to another one before removing it"
            ));
        }
        let (_held, mut book) = self.book()?;
        let vault = Vault::for_machine(&data_dir);
        for reference in entry
            .environment
            .iter()
            .filter_map(|var| var.secret.as_ref())
        {
            vault.remove(reference).map_err(|error| {
                format!(
                    "instance {id} not removed: its key stays in the vault ({reference}): {error}"
                )
            })?;
        }
        // A declarative instance is written by hand: its `home` may name any folder of
        // the data directory, and orcharness never made it, so it is never erased.
        let home = match super::declarative::is(engine) {
            true => None,
            false => entry.home.managed_dir(&data_dir)?,
        };
        if let Some(home) = home {
            match std::fs::remove_dir_all(&home) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(format!(
                        "instance {id} not removed: its key is removed from the vault, but its folder {} stays ({e})",
                        home.display()
                    ))
                }
            }
        }
        book.remove(&id);
        store::save(&data_dir, &book)?;
        drop(sessions);
        super::identity::remember(&data_dir, &id, None);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Availability;

    const KEY: &str = "sk-ant-api03-test-0123456789abcdef";

    fn host() -> (tempfile::TempDir, HarnessHost) {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().to_path_buf());
        (dir, host)
    }

    fn add_key(host: &HarnessHost, label: &str, key: &str) -> Result<InstanceView, String> {
        host.add_provider_instance(InstanceAdd {
            driver: "claude".into(),
            label: label.into(),
            auth: AuthMethod::ApiKey,
            endpoint: None,
            api_key: Some(key.into()),
        })
    }

    fn reference(id: &str) -> String {
        reference_for(&InstanceId::parse(id).unwrap(), "ANTHROPIC_API_KEY").unwrap()
    }

    /// Everything the machine keeps of instances, but the vault: the key is in none.
    fn written(data: &Path) -> String {
        std::fs::read_to_string(store::path(data)).unwrap_or_default()
            + &std::fs::read_to_string(data.join(super::super::identity::FILE)).unwrap_or_default()
    }

    #[test]
    fn an_api_key_instance_is_added_changed_and_removed_without_its_key_leaving_the_vault() {
        let (dir, host) = host();
        let data = dir.path();
        let view = add_key(&host, "Clé perso", &format!("{KEY}\n{KEY}")).unwrap_err();
        assert!(!view.contains(KEY), "{view}");
        let view = add_key(&host, "Clé perso", &format!("  {KEY}  ")).unwrap();
        assert_eq!(view.id.as_str(), "claude-cle-perso");
        assert_eq!(
            (view.auth, view.availability.clone()),
            (AuthMethod::ApiKey, Availability::Ready)
        );
        assert_eq!(view.label.as_deref(), Some("Clé perso"));
        let shown = serde_json::to_string(&view).unwrap();
        assert!(!shown.contains(KEY) && !shown.contains("sk-ant"), "{shown}");
        let home = data.join(HOMES).join("claude-cle-perso");
        assert!(home.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&home).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        let vault = Vault::for_machine(data);
        let kept = vault.get(&reference("claude-cle-perso")).unwrap().unwrap();
        assert_eq!(kept.expose(), KEY, "trimmed, kept whole");
        assert!(!written(data).contains(KEY));

        // Renamed, turned off, its key replaced: the reference stays.
        let off = host
            .update_provider_instance(InstanceUpdate {
                instance: "claude-cle-perso".into(),
                label: Some("Clé équipe".into()),
                enabled: Some(false),
                api_key: Some(format!("{KEY}-2")),
            })
            .unwrap();
        assert_eq!(off.label.as_deref(), Some("Clé équipe"));
        assert_eq!(off.availability, Availability::Disabled);
        let rotated = vault.get(&reference("claude-cle-perso")).unwrap().unwrap();
        assert_eq!(rotated.expose(), format!("{KEY}-2"));
        assert!(!serde_json::to_string(&off).unwrap().contains(KEY));

        host.remove_provider_instance("claude-cle-perso").unwrap();
        assert!(!home.exists());
        assert!(!vault.contains(&reference("claude-cle-perso")).unwrap());
        let ids: Vec<String> = host
            .provider_instances()
            .unwrap()
            .into_iter()
            .map(|v| v.id.to_string())
            .collect();
        assert!(!ids.contains(&"claude-cle-perso".to_owned()));
        // A removed id is never given again.
        let again = add_key(&host, "Clé perso", KEY).unwrap();
        assert_eq!(again.id.as_str(), "claude-cle-perso-2");
        assert!(!written(data).contains(KEY));
    }

    #[test]
    fn a_subscription_instance_is_an_account_of_its_driver() {
        let (dir, host) = host();
        let view = host
            .add_provider_instance(InstanceAdd {
                driver: "claude".into(),
                label: "Travail".into(),
                auth: AuthMethod::Subscription,
                endpoint: None,
                api_key: None,
            })
            .unwrap();
        let account = view.legacy_account.clone().expect("an account");
        assert_eq!(view.id.as_str(), format!("claude-{account}"));
        let folder = dir.path().join("claude-accounts").join(&account);
        assert!(folder.is_dir());
        let renamed = host
            .update_provider_instance(InstanceUpdate {
                instance: view.id.to_string(),
                label: Some("Équipe".into()),
                enabled: None,
                api_key: None,
            })
            .unwrap();
        assert_eq!(renamed.label.as_deref(), Some("Équipe"));
        let refused = host
            .update_provider_instance(InstanceUpdate {
                instance: view.id.to_string(),
                label: None,
                enabled: None,
                api_key: Some(KEY.into()),
            })
            .unwrap_err();
        assert!(
            refused.contains("has no API key") && !refused.contains(KEY),
            "{refused}"
        );
        // A subscription takes no key.
        let refused = host
            .add_provider_instance(InstanceAdd {
                driver: "claude".into(),
                label: "Autre".into(),
                auth: AuthMethod::Subscription,
                endpoint: None,
                api_key: Some(KEY.into()),
            })
            .unwrap_err();
        assert!(!refused.contains(KEY));
        if orcharness_kernel_sandbox::require().is_ok() {
            host.remove_provider_instance(view.id.as_str()).unwrap();
            assert!(!folder.exists());
        }
    }

    /// The vault refuses the key: no entry, no home. The book refuses the entry: the key
    /// leaves the vault again, the home too.
    #[test]
    fn a_failure_leaves_no_key_without_its_entry_nor_an_entry_without_its_key() {
        let (dir, host) = host();
        let data = dir.path();
        std::fs::write(data.join(crate::providers::vault::DIR), "not a folder").unwrap();
        let error = add_key(&host, "Clé", KEY).unwrap_err();
        assert!(!error.contains(KEY), "{error}");
        assert!(!data.join(HOMES).join("claude-cle").exists());
        assert!(!written(data).contains("claude-cle"));
        std::fs::remove_file(data.join(crate::providers::vault::DIR)).unwrap();

        // A book of a newer orcharness is never written over.
        std::fs::write(
            store::path(data),
            r#"{"version": 99, "instances": {}, "removed": []}"#,
        )
        .unwrap();
        let error = add_key(&host, "Clé", KEY).unwrap_err();
        assert!(
            error.contains("not saved") && !error.contains(KEY),
            "{error}"
        );
        assert!(!Vault::for_machine(data)
            .contains(&reference("claude-cle"))
            .unwrap());
        assert!(!data.join(HOMES).join("claude-cle").exists());
    }

    #[test]
    fn default_and_borrowed_instances_are_never_removed_and_keep_no_key() {
        let (_dir, host) = host();
        for id in ["claude", "claude-cli", "codex", "codex-cli"] {
            assert!(host.remove_provider_instance(id).is_err(), "{id}");
        }
        let renamed = host
            .update_provider_instance(InstanceUpdate {
                instance: "claude".into(),
                label: Some("Perso".into()),
                enabled: Some(false),
                api_key: None,
            })
            .unwrap();
        assert_eq!(renamed.label.as_deref(), Some("Perso"));
        assert_eq!(renamed.availability, Availability::Disabled);
        let listed = host.provider_instances().unwrap();
        let default = listed.iter().find(|v| v.id.as_str() == "claude").unwrap();
        assert_eq!(default.availability, Availability::Disabled);
        let refused = host
            .update_provider_instance(InstanceUpdate {
                instance: "claude-cli".into(),
                label: None,
                enabled: None,
                api_key: Some(KEY.into()),
            })
            .unwrap_err();
        assert!(!refused.contains(KEY), "{refused}");
        // OpenCode's providers connect in its terminal.
        let refused = host
            .add_provider_instance(InstanceAdd {
                driver: "opencode".into(),
                label: "Clé".into(),
                auth: AuthMethod::ApiKey,
                endpoint: None,
                api_key: Some(KEY.into()),
            })
            .unwrap_err();
        assert!(!refused.contains(KEY), "{refused}");
    }

    #[test]
    fn the_debug_of_a_call_never_shows_its_key() {
        let add = InstanceAdd {
            driver: "claude".into(),
            label: "Clé".into(),
            auth: AuthMethod::ApiKey,
            endpoint: None,
            api_key: Some(KEY.into()),
        };
        assert!(!format!("{add:?}").contains(KEY));
    }
}
