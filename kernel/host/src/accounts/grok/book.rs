//! Registry for named Grok accounts, separate from their credentials.
use super::{storage, AccountId, BORROWED};
use crate::engines::{AccountBook, EngineAccount, Listing};
use orcharness_kernel_engine_claude::accounts::label;
use serde::{Deserialize, Serialize};
use std::path::Path;

const META: &str = "account.json";
const UNKNOWN: &str = "This Grok account no longer exists. Pick an account that is available.";
const UNREADABLE: &str = "Cannot read the Grok account registration.";
const DEFAULT: &str = "The main Grok account can only be signed in or out.";

#[derive(Deserialize, Serialize)]
struct Metadata {
    label: String,
    created_at_ms: i64,
}

pub(crate) fn book() -> AccountBook {
    AccountBook {
        list,
        create,
        rename,
        remove,
        require,
        folders,
        home: |account| format!("grok-home/{account}"),
    }
}

fn list(at: &Listing<'_>) -> Result<Vec<EngineAccount>, String> {
    let mut entries = Vec::new();
    for id in [AccountId::cli(), AccountId::default()] {
        let view = super::account(at.data_dir, &id);
        if id.is_cli() && !view.connected {
            continue;
        }
        entries.push(EngineAccount {
            id: id.to_string(),
            label: None,
            created_at_ms: None,
            borrowed: id.is_cli(),
            error: view.error.or_else(|| {
                let refused = id
                    .is_cli()
                    .then(|| crate::engines::grok_cli_refusal(at.data_dir));
                refused.flatten().map(str::to_owned)
            }),
        });
    }
    entries.extend(folders(at.data_dir)?);
    Ok(entries)
}

fn metadata(store: &storage::Store) -> Result<Option<Metadata>, String> {
    if !store.exists()? {
        return Ok(None);
    }
    let Some(bytes) = storage::read_private(&store.directory.join(META))? else {
        return Ok(None);
    };
    let meta: Metadata = serde_json::from_slice(&bytes).map_err(|_| UNREADABLE)?;
    label(&meta.label).map_err(|_| UNREADABLE)?;
    Ok(Some(meta))
}

fn entry(id: &AccountId, meta: Metadata) -> EngineAccount {
    EngineAccount {
        id: id.to_string(),
        label: Some(meta.label),
        created_at_ms: Some(meta.created_at_ms),
        error: None,
        borrowed: false,
    }
}

fn folders(data_dir: &Path) -> Result<Vec<EngineAccount>, String> {
    let root = storage::root(data_dir);
    if !storage::directory(&root, true)? {
        return Ok(Vec::new());
    }
    let mut entries = Vec::new();
    for child in std::fs::read_dir(root).map_err(|_| UNREADABLE)? {
        let child = child.map_err(|_| UNREADABLE)?;
        if !child.file_type().map_err(|_| UNREADABLE)?.is_dir() {
            continue;
        }
        let Some(id) = child
            .file_name()
            .to_str()
            .and_then(|name| AccountId::parse(name).ok())
        else {
            continue;
        };
        if id.is_default() || id.is_cli() {
            continue;
        }
        match metadata(&storage::managed(data_dir, &id)) {
            Ok(Some(meta)) => entries.push(entry(&id, meta)),
            Ok(None) => {}
            Err(error) => entries.push(EngineAccount {
                id: id.to_string(),
                label: None,
                created_at_ms: None,
                error: Some(error),
                borrowed: false,
            }),
        }
    }
    entries.sort_by(|a, b| (a.created_at_ms, &a.id).cmp(&(b.created_at_ms, &b.id)));
    Ok(entries)
}

pub(super) fn require(data_dir: &Path, id: &AccountId) -> Result<(), String> {
    if id.is_default() || id.is_cli() {
        return Ok(());
    }
    metadata(&storage::managed(data_dir, id))?
        .map(|_| ())
        .ok_or_else(|| UNKNOWN.into())
}

fn create(data_dir: &Path, name: &str) -> Result<EngineAccount, String> {
    let name = label(name).map_err(|error| error.to_string())?;
    for _ in 0..16 {
        let mut suffix = [0; 8];
        getrandom::fill(&mut suffix).map_err(|_| "Cannot choose a new Grok account identifier.")?;
        let id = AccountId::parse(&format!("account-{:016x}", u64::from_be_bytes(suffix)))
            .expect("generated Grok account identifier");
        let store = storage::managed(data_dir, &id);
        if !store.reserve()? {
            continue;
        }
        let _held = store.lock()?;
        let meta = Metadata {
            label: name,
            created_at_ms: crate::accounts::now_ms(),
        };
        storage::write_private(&store.directory.join(META), &meta)?;
        return Ok(entry(&id, meta));
    }
    Err("Cannot choose a new Grok account identifier.".into())
}

fn rename(data_dir: &Path, id: &AccountId, display: &str) -> Result<EngineAccount, String> {
    editable(id)?;
    let display = label(display).map_err(|error| error.to_string())?;
    let store = storage::managed(data_dir, id);
    let _held = store.lock_existing()?.ok_or(UNKNOWN)?;
    let mut meta = metadata(&store)?.ok_or(UNKNOWN)?;
    meta.label = display;
    storage::write_private(&store.directory.join(META), &meta)?;
    Ok(entry(id, meta))
}

fn remove(data_dir: &Path, id: &AccountId) -> Result<(), String> {
    editable(id)?;
    let store = storage::managed(data_dir, id);
    let _held = store.lock_existing()?.ok_or(UNKNOWN)?;
    require(data_dir, id)?;
    super::sign_out(data_dir, id)?;
    // Its conversations go with it.
    match std::fs::remove_dir_all(super::work_dir(data_dir, id)) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err("Cannot remove the folder of this Grok account.".into());
        }
        _ => {}
    }
    // The unregistered directory retains its lock inode. Another process
    // opening the old path will acquire the same lock and then see it is gone.
    storage::remove_private(&store.directory.join(META))
}

fn editable(id: &AccountId) -> Result<(), String> {
    if id.is_cli() {
        return Err(BORROWED.into());
    }
    if id.is_default() {
        return Err(DEFAULT.into());
    }
    Ok(())
}
