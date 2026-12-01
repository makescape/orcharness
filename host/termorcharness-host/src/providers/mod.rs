//! Provider instances, the model of T3 Code (`docs/agents/provider-instances.md`):
//! a driver is an entry of `ENGINES`, an instance one identity it runs on (a home,
//! a sign-in method, a name). A machine keeps its own in `providers.json`.
//!
//! Each driver has a default instance named after it (`claude`, `codex`) and, when it
//! borrows the machine's CLI login, `<driver>-cli`: neither needs an entry in the file.
//! The accounts termorcharness had before (`claude-accounts/<id>/`) become `claude-<id>`, in
//! the same folder, imported again at every read until the window and the journal
//! speak of instances: the old account calls stay the way to create, rename and
//! remove them, and the book follows. Nothing is moved, nothing is erased here.
pub(crate) mod declarative;
pub(crate) mod drivers;
pub mod endpoint;
mod env;
mod identity;
mod launch;
mod manage;
mod model;
pub mod openrouter;
pub(crate) mod store;
pub mod vault;

#[cfg(test)]
mod tests;

pub use endpoint::ApiEndpoint;
pub use env::{mask_for_task, resolve_env, SECRET_VARS};
pub(crate) use identity::flag_accounts;
pub use identity::{Identity, ListedAccount};
pub use launch::{bind_default, mask, Bound};
pub use manage::{InstanceAdd, InstanceUpdate};
pub use model::{
    AuthMethod, Availability, Endpoint, EnvVar, Home, Instance, InstanceId, InstanceView,
};
pub use vault::{reference_for, Backend, Vault};

use crate::engines::{AccountId, EngineChoice};
use crate::HarnessHost;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use store::Book;
use termorcharness_core::flags::Flags;

/// The instance an old journal or session names by engine and account: the default
/// account is the driver's default instance, `cli` its borrowed one, any other
/// `<driver>-<account>`. Fixed, so it needs no table: the account ids were already
/// lowercase slugs, and instance ids are never given again once removed.
pub fn instance_of(engine: EngineChoice, account: &AccountId) -> InstanceId {
    if account.is_default() {
        InstanceId::default_of(engine.id())
    } else if account.is_cli() {
        InstanceId::borrowed_of(engine.id())
    } else {
        InstanceId::of(engine.id(), account.as_str())
    }
}

impl HarnessHost {
    /// The instances of this machine, every driver of the registry in its order: the
    /// borrowed login first, the default instance, then the others by creation. Brings
    /// the book up to date with the account folders first, and writes it only if that
    /// changed something. A book that cannot be read is an error, never replaced.
    pub fn provider_instances(&self) -> Result<Vec<InstanceView>, String> {
        let ready = self.ready_ref()?;
        let _one = ready.providers.lock().map_err(|e| e.to_string())?;
        let mut book = store::load(&ready.data_dir)?;
        if import(&ready.data_dir, &mut book)? {
            store::save(&ready.data_dir, &book)?;
        }
        let engine_sandbox = termorcharness_core::engine::engine_sandboxed(&ready.flags);
        Ok(views(&ready.data_dir, &ready.flags, &book, engine_sandbox))
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Brings the book up to date with the account folders of every driver that has
/// several: a new folder becomes an instance, a renamed one gets its new name, a
/// folder removed by the old call removes its instance. True if the book changed.
fn import(data_dir: &Path, book: &mut Book) -> Result<bool, String> {
    let mut changed = false;
    for engine in EngineChoice::all() {
        let Ok(accounts) = engine.accounts() else {
            continue;
        };
        let folders = (accounts.folders)(data_dir)?;
        let mut present = Vec::new();
        for folder in &folders {
            let Ok(account) = AccountId::parse(&folder.id) else {
                continue;
            };
            if account.is_default() || account.is_cli() {
                continue;
            }
            let id = instance_of(engine, &account);
            present.push(id.clone());
            if book.removed.contains(id.as_str()) {
                continue;
            }
            match book.get(&id) {
                // An entry this build cannot read is left as it is, and an instance that
                // is no account (an API key) never becomes one of the same id.
                Some(Err(_)) => {}
                Some(Ok(instance)) if instance.legacy_account.is_none() => {}
                Some(Ok(mut instance)) => {
                    if instance.label != folder.label {
                        instance.label.clone_from(&folder.label);
                        book.put(&id, &instance)?;
                        changed = true;
                    }
                }
                None => {
                    let instance = Instance {
                        driver: engine.id().to_owned(),
                        label: folder.label.clone(),
                        home: Home::Managed((accounts.home)(&account)),
                        auth: engine.instances().auth[0],
                        environment: Vec::new(),
                        enabled: true,
                        created_at_ms: folder.created_at_ms.or_else(|| Some(now_ms())),
                        legacy_account: Some(account.to_string()),
                        endpoint: None,
                        base_url: None,
                        protocol: None,
                        models: None,
                    };
                    book.put(&id, &instance)?;
                    changed = true;
                }
            }
        }
        // A folder the old call removed takes its instance with it.
        let gone: Vec<InstanceId> = book
            .instances
            .iter()
            .filter_map(|(id, value)| {
                let instance = store::decode(value).ok()?;
                let id = InstanceId::parse(id).ok()?;
                let legacy = instance.driver == engine.id() && instance.legacy_account.is_some();
                (legacy && !present.contains(&id)).then_some(id)
            })
            .collect();
        for id in gone {
            book.remove(&id);
            changed = true;
        }
    }
    Ok(changed)
}

/// The implicit instances of a driver, as the file would hold them.
fn implicit(engine: EngineChoice) -> Vec<(InstanceId, Instance)> {
    let spec = engine.instances();
    // An API-only driver has no empty implicit account; each key is explicitly added.
    if spec.auth == [AuthMethod::ApiKey] {
        return Vec::new();
    }
    let instance = |home| Instance {
        driver: engine.id().to_owned(),
        label: None,
        home,
        auth: spec.auth[0],
        environment: Vec::new(),
        enabled: true,
        created_at_ms: None,
        legacy_account: None,
        endpoint: None,
        base_url: None,
        protocol: None,
        models: None,
    };
    let mut implicit = Vec::new();
    if spec.borrowed_login {
        implicit.push((
            InstanceId::borrowed_of(engine.id()),
            instance(Home::Borrowed),
        ));
    }
    implicit.push((
        InstanceId::default_of(engine.id()),
        instance(Home::Managed(spec.home.to_owned())),
    ));
    implicit
}

fn views(data_dir: &Path, flags: &Flags, book: &Book, engine_sandbox: bool) -> Vec<InstanceView> {
    let mut views = Vec::new();
    let mut listed = std::collections::BTreeSet::new();
    // The declarative driver is out of the registry's list: its instances are listed
    // under it while its flag is on. Off, they are entries of no driver of this build,
    // listed below exactly as before the driver existed.
    let declarative = declarative::flag_on(data_dir)
        .is_ok()
        .then(EngineChoice::declarative);
    for engine in EngineChoice::open(flags).chain(declarative) {
        let defaults = implicit(engine);
        let mut own: Vec<(InstanceId, Result<Instance, String>)> = defaults
            .iter()
            .map(|(id, instance)| (id.clone(), book.get(id).unwrap_or(Ok(instance.clone()))))
            .collect();
        let mut others: Vec<(InstanceId, Result<Instance, String>)> = book
            .instances
            .iter()
            .filter_map(|(id, value)| {
                let id = InstanceId::parse(id).ok()?;
                let instance = store::decode(value);
                let mine = instance.as_ref().is_ok_and(|i| i.driver == engine.id());
                (mine && !defaults.iter().any(|(d, _)| *d == id)).then_some((id, instance))
            })
            .collect();
        others.sort_by_key(|(id, instance)| {
            (
                instance.as_ref().ok().and_then(|i| i.created_at_ms),
                id.clone(),
            )
        });
        own.extend(others);
        for (id, instance) in own {
            listed.insert(id.to_string());
            let mut view = view(data_dir, engine, id, instance);
            // A borrowed login the engine's sandbox cannot run (Claude's under AppContainer
            // and Landlock) says so here rather than at its first turn. It is refused, never
            // run unsandboxed.
            let refusal = (engine.instances().borrowed_refusal)(engine_sandbox);
            if let (true, Availability::Ready, Some(reason)) =
                (view.borrowed, &view.availability, refusal)
            {
                view.availability = Availability::Unavailable(reason.to_owned());
            }
            views.push(view);
        }
    }
    // Entries of no driver of this build (a newer one's, or one that cannot be read):
    // listed unavailable, kept in the file.
    for (id, value) in &book.instances {
        if listed.contains(id) {
            continue;
        }
        let Ok(id) = InstanceId::parse(id) else {
            continue;
        };
        let instance = store::decode(value);
        // An engine behind a gate this host keeps closed (agy): kept in the file, not listed.
        let closed = |driver: &str| {
            crate::engines::GATED
                .iter()
                .any(|entry| entry.id == driver && !entry.is_open(flags))
        };
        if instance.as_ref().is_ok_and(|i| closed(&i.driver)) {
            continue;
        }
        let driver = instance
            .as_ref()
            .map_or_else(|_| String::new(), |i| i.driver.clone());
        let reason = match &instance {
            Err(e) => e.clone(),
            Ok(i) => format!(
                "moteur « {} » inconnu de cette version de termorcharness",
                i.driver
            ),
        };
        views.push(InstanceView {
            id,
            driver,
            label: instance.as_ref().ok().and_then(|i| i.label.clone()),
            auth: instance
                .as_ref()
                .map_or(AuthMethod::Subscription, |i| i.auth),
            borrowed: false,
            default: false,
            availability: Availability::Unavailable(reason),
            created_at_ms: instance.as_ref().ok().and_then(|i| i.created_at_ms),
            legacy_account: instance.ok().and_then(|i| i.legacy_account),
            duplicate_of: None,
            endpoint: None,
            base_url: None,
        });
    }
    identity::flag_views(data_dir, &mut views);
    views
}

fn view(
    data_dir: &Path,
    engine: EngineChoice,
    id: InstanceId,
    instance: Result<Instance, String>,
) -> InstanceView {
    let default = id == InstanceId::default_of(engine.id());
    let instance = match instance {
        Ok(instance) => instance,
        Err(reason) => {
            return InstanceView {
                id,
                driver: engine.id().to_owned(),
                label: None,
                auth: engine.instances().auth[0],
                borrowed: false,
                default,
                availability: Availability::Unavailable(reason),
                created_at_ms: None,
                legacy_account: None,
                duplicate_of: None,
                endpoint: None,
                base_url: None,
            }
        }
    };
    let availability = availability(data_dir, engine, default, &instance);
    let endpoint = endpoint::of(engine, &instance)
        .ok()
        .flatten()
        .map(|api| api.endpoint);
    // Only the declarative driver reads an address of its entry; shown as written.
    let base_url = declarative::is(engine)
        .then(|| instance.base_url.as_ref()?.as_str().map(str::to_owned))
        .flatten();
    InstanceView {
        id,
        driver: instance.driver,
        label: instance.label,
        auth: instance.auth,
        borrowed: instance.home == Home::Borrowed,
        default,
        availability,
        created_at_ms: instance.created_at_ms,
        legacy_account: instance.legacy_account,
        duplicate_of: None,
        endpoint,
        base_url,
    }
}

/// Whether sessions may start on it. Whether it is signed in is the account's read,
/// not this: here only what makes it unusable whatever its login.
fn availability(
    data_dir: &Path,
    engine: EngineChoice,
    default: bool,
    instance: &Instance,
) -> Availability {
    // A declarative instance says first that its flag is off, then what is wrong with
    // its address, protocol or models, before its key.
    let declarative = declarative::is(engine);
    if declarative {
        if let Err(reason) = declarative::flag_on(data_dir).and(declarative::check(instance)) {
            return Availability::Unavailable(reason);
        }
    }
    let spec = engine.instances();
    if !spec.auth.contains(&instance.auth) {
        return Availability::Unavailable(format!(
            "{} ne prend pas cette méthode de connexion en charge",
            engine.name()
        ));
    }
    if instance.home == Home::Borrowed && !spec.borrowed_login {
        return Availability::Unavailable(format!(
            "{} n’emprunte pas le login de son CLI",
            engine.name()
        ));
    }
    // What the environment holds first (its own reasons), then where it is sent.
    if let Err(reason) = env::check(engine, instance, &Vault::for_machine(data_dir)) {
        return Availability::Unavailable(reason);
    }
    if let Err(reason) = endpoint::of(engine, instance) {
        return Availability::Unavailable(reason);
    }
    match instance.home.managed_dir(data_dir) {
        Err(reason) => return Availability::Unavailable(reason),
        // The default home is made by its first sign-in; any other by its creation. A
        // declarative instance is written by hand and keeps nothing in its home.
        Ok(Some(dir)) if !default && !declarative && !dir.is_dir() => {
            return Availability::Unavailable(format!(
                "dossier de l’instance absent : {}",
                dir.display()
            ))
        }
        Ok(_) => {}
    }
    if instance.enabled {
        Availability::Ready
    } else {
        Availability::Disabled
    }
}
