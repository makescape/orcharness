//! Recover only a server authenticated with this profile's private, persisted credential.
use super::{
    server::Server,
    settings::{self, Settings},
};
use crate::providers::Vault;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
#[derive(Serialize, Deserialize)]
pub struct Record {
    pub base: String,
    pub pid: u32,
    pub password_ref: String,
}
pub fn path(data: &Path, settings: &Settings) -> Result<PathBuf, String> {
    Ok(data
        .join("native-opencode/servers")
        .join(format!("{}.json", settings::profile(settings)?)))
}
pub fn read(data: &Path, settings: &Settings) -> Result<Option<(Record, PathBuf)>, String> {
    let path = path(data, settings)?;
    match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 8192 => {
            let record: Record = serde_json::from_slice(&bytes)
                .map_err(|_| "registre du serveur OpenCode illisible")?;
            let url = reqwest::Url::parse(&record.base)
                .map_err(|_| "registre du serveur OpenCode invalide")?;
            if url.scheme() != "http"
                || url.host_str() != Some("127.0.0.1")
                || url.port().is_none()
                || record.pid == 0
            {
                return Err("registre du serveur OpenCode hors machine".into());
            }
            Ok(Some((record, path)))
        }
        Ok(_) => Err("registre du serveur OpenCode trop volumineux".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}
pub fn write(
    data: &Path,
    settings: &Settings,
    server: &Server,
    pid: u32,
) -> Result<(PathBuf, String), String> {
    let path = path(data, settings)?;
    let folder = path.parent().ok_or("dossier de registre absent")?;
    std::fs::create_dir_all(folder).map_err(|e| e.to_string())?;
    termorcharness_platform::restrict_dir(folder).map_err(|e| e.to_string())?;
    let reference = format!("opencode-runtime-{}", settings::random()?);
    let vault = Vault::for_machine(data);
    vault.put(&reference, &server.password)?;
    let result = (|| {
        let record = Record {
            base: server.base.clone(),
            pid,
            password_ref: reference.clone(),
        };
        let mut file = tempfile::NamedTempFile::new_in(folder).map_err(|e| e.to_string())?;
        termorcharness_platform::restrict_file(file.path()).map_err(|e| e.to_string())?;
        use std::io::Write;
        file.write_all(&serde_json::to_vec(&record).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        file.as_file().sync_all().map_err(|e| e.to_string())?;
        file.persist(&path).map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(clean) = vault.remove(&reference) {
            eprintln!("[termorcharness] nettoyage coffre serveur : {clean}");
        }
        return Err(error);
    }
    Ok((path, reference))
}
pub fn clear(data: &Path, path: &Path, reference: &str) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    Vault::for_machine(data).remove(reference)?;
    Ok(())
}
