//! Stable native conversation identity, scoped to a harness task and provider profile.
use super::{forms::valid_id, server::Server, settings::Settings};
use serde::{Deserialize, Serialize};
use std::path::Path;
#[derive(Serialize, Deserialize)]
struct Saved {
    profile: String,
    session: String,
}
pub fn bind(
    data: &Path,
    task: &str,
    current: &str,
    server: &Server,
    settings: &Settings,
) -> Result<String, String> {
    if task.is_empty() || !valid_id(task, "") {
        return Err("identifiant de tâche natif invalide".into());
    }
    let folder = data.join("native-opencode/sessions");
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    termorcharness_platform::restrict_dir(&folder).map_err(|e| e.to_string())?;
    let path = folder.join(format!("{task}.json"));
    let profile = super::settings::profile(settings)?;
    let previous = match std::fs::read(&path) {
        Ok(bytes) if bytes.len() < 4096 => Some(
            serde_json::from_slice::<Saved>(&bytes)
                .map_err(|_| "identité de conversation native illisible")?,
        ),
        Ok(_) => return Err("identité de conversation native trop volumineuse".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.to_string()),
    };
    if let Some(saved) = previous.filter(|s| s.profile == profile) {
        if !valid_id(&saved.session, "ses") {
            return Err("identifiant de conversation native invalide".into());
        }
        match server.call(
            reqwest::Method::GET,
            &format!("/api/session/{}", saved.session),
            None,
        ) {
            Ok(_) => {
                if current != saved.session {
                    server.call(
                        reqwest::Method::DELETE,
                        &format!("/api/session/{current}"),
                        None,
                    )?;
                }
                return Ok(saved.session);
            }
            Err(error) if error.ends_with("HTTP 404") => {}
            Err(error) => return Err(error),
        }
    }
    let next = Saved {
        profile,
        session: current.into(),
    };
    let mut file = tempfile::NamedTempFile::new_in(&folder).map_err(|e| e.to_string())?;
    termorcharness_platform::restrict_file(file.path()).map_err(|e| e.to_string())?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec(&next).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    file.as_file().sync_all().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.to_string())?;
    Ok(current.into())
}
