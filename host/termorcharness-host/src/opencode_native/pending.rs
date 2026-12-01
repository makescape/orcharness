//! A borrowed server can outlive the host. Remember its turn before sending it.
use super::{forms::valid_id, server::Server, settings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    time::Instant,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    endpoint: String,
    inbox: Option<String>,
}

fn folder(data: &Path) -> PathBuf {
    data.join("native-opencode/pending")
}

fn endpoint(url: &str) -> String {
    format!("{:x}", Sha256::digest(url.as_bytes()))
}

fn sync(folder: &Path) -> Result<(), String> {
    #[cfg(unix)]
    fs::File::open(folder)
        .and_then(|file| file.sync_all())
        .map_err(|error| error.to_string())?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

pub(crate) fn record(
    data: &Path,
    url: &str,
    session: &str,
    inbox: Option<&str>,
) -> Result<(), String> {
    if url.is_empty() {
        return Ok(());
    }
    if !valid_id(session, "ses") || inbox.is_some_and(|id| !valid_id(id, "msg")) {
        return Err("identifiant OpenCode invalide".into());
    }
    let folder = folder(data);
    termorcharness_platform::private_dir(&folder).map_err(|error| error.to_string())?;
    sync(data)?;
    sync(&data.join("native-opencode"))?;
    let mut temp = tempfile::NamedTempFile::new_in(&folder).map_err(|error| error.to_string())?;
    serde_json::to_writer(
        &mut temp,
        &Pending {
            endpoint: endpoint(url),
            inbox: inbox.map(str::to_owned),
        },
    )
    .map_err(|error| error.to_string())?;
    temp.flush()
        .and_then(|()| temp.as_file().sync_all())
        .map_err(|error| error.to_string())?;
    temp.persist(folder.join(format!("{session}.json")))
        .map_err(|error| error.to_string())?;
    sync(&folder)
}

pub(super) fn clear(data: &Path, session: &str) -> Result<(), String> {
    let folder = folder(data);
    match fs::remove_file(folder.join(format!("{session}.json"))) {
        Ok(()) => sync(&folder),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

fn read(data: &Path) -> Result<Vec<(String, Pending)>, String> {
    let entries = match fs::read_dir(folder(data)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.to_string()),
    };
    let mut pending = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let name = entry.file_name();
        // A crash before rename can leave an uncommitted tempfile.
        if name.to_str().is_some_and(|name| name.starts_with(".tmp")) {
            continue;
        }
        let session = name
            .to_str()
            .and_then(|name| name.strip_suffix(".json"))
            .filter(|id| valid_id(id, "ses"))
            .ok_or("registre d’arrêt OpenCode invalide")?;
        let path = entry.path();
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        if !metadata.is_file() || metadata.len() > 1024 {
            return Err("registre d’arrêt OpenCode invalide".into());
        }
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(error) => return Err(error.to_string()),
        };
        let record: Pending =
            serde_json::from_slice(&bytes).map_err(|_| "registre d’arrêt OpenCode illisible")?;
        if record
            .inbox
            .as_deref()
            .is_some_and(|id| !valid_id(id, "msg"))
        {
            return Err("identifiant de message OpenCode invalide".into());
        }
        pending.push((session.to_owned(), record));
    }
    Ok(pending)
}

pub(super) fn check_endpoint(data: &Path, url: &str) -> Result<(), String> {
    let expected = endpoint(url);
    if read(data)?
        .iter()
        .any(|(_, record)| record.endpoint != expected)
    {
        return Err("arrêt OpenCode non confirmé : conserve l’adresse du serveur".into());
    }
    Ok(())
}

pub(super) fn settle_previous(
    data: &Path,
    server: &Server,
    session: &str,
    deadline: Instant,
) -> Result<(), String> {
    if let Some((_, entry)) = read(data)?.into_iter().find(|(id, _)| id == session) {
        if entry.endpoint != endpoint(&server.base) {
            return Err("arrêt OpenCode non confirmé : l’adresse du serveur a changé".into());
        }
        confirm(data, server, session, entry, deadline)?;
    }
    Ok(())
}

fn confirm(
    data: &Path,
    server: &Server,
    session: &str,
    entry: Pending,
    deadline: Instant,
) -> Result<(), String> {
    server.stop_session(session, entry.inbox.as_deref(), deadline)?;
    // A lost response hides the inbox ID. The server can still hold the
    // input after interruption. Do not cancel unrelated input by guessing.
    if entry.inbox.is_none() {
        server.confirm_empty_inbox(session, deadline)?;
    }
    clear(data, session)
}

pub(crate) fn stop(data: &Path, deadline: Instant) -> Result<(), String> {
    let pending = read(data)?;
    if pending.is_empty() {
        return Ok(());
    }
    let settings = settings::load(data)?;
    let expected = endpoint(&settings.server_url);
    if settings.server_url.is_empty() || pending.iter().any(|(_, entry)| entry.endpoint != expected)
    {
        return Err("arrêt OpenCode non confirmé : l’adresse du serveur a changé".into());
    }
    let server = Server::external(data, &settings)?;
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return Err("délai d’arrêt OpenCode dépassé".into());
    }
    server.verify_with_timeout(left)?;
    for (session, entry) in pending {
        confirm(data, &server, &session, entry, deadline)
            .map_err(|error| format!("arrêt OpenCode non confirmé pour {session} : {error}"))?;
    }
    Ok(())
}
