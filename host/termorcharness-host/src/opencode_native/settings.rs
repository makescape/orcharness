//! Native provider settings. Passwords and environment values stay in the host vault.
use crate::{providers::Vault, HarnessHost};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path, sync::Mutex};
use termorcharness_core::engine_env::SecretValue;
static WRITE: Mutex<()> = Mutex::new(());
const FILE: &str = "opencode-native.json";
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub label: String,
    pub binary_path: String,
    pub server_url: String,
    pub password_ref: Option<String>,
    pub environment: Vec<Variable>,
    pub custom_models: Vec<CustomModel>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            label: "OpenCode".into(),
            binary_path: "opencode".into(),
            server_url: String::new(),
            password_ref: None,
            environment: Vec::new(),
            custom_models: Vec::new(),
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Variable {
    pub name: String,
    pub reference: String,
}
pub use termorcharness_rpc::opencode::{CustomModel, Update, VariableUpdate, View};
pub fn load(data: &Path) -> Result<Settings, String> {
    match std::fs::read(data.join(FILE)) {
        Ok(bytes) if bytes.len() <= 128 * 1024 => serde_json::from_slice(&bytes).map_err(|e| {
            format!(
                "configuration OpenCode illisible (ligne {}, colonne {})",
                e.line(),
                e.column()
            )
        }),
        Ok(_) => Err("configuration OpenCode trop volumineuse".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(format!("configuration OpenCode illisible : {e}")),
    }
}
pub fn view(settings: Settings) -> View {
    View {
        enabled: settings.enabled,
        label: settings.label,
        binary_path: settings.binary_path,
        server_url: settings.server_url,
        password_set: settings.password_ref.is_some(),
        environment: settings.environment.into_iter().map(|v| v.name).collect(),
        custom_models: settings.custom_models,
    }
}
pub fn secret(data: &Path, reference: Option<&str>) -> Result<Option<SecretValue>, String> {
    reference
        .map(|r| {
            Vault::for_machine(data)
                .get(r)?
                .ok_or_else(|| "secret OpenCode absent du coffre".into())
        })
        .transpose()
}
pub fn secrets(data: &Path, s: &Settings) -> Result<Vec<(String, SecretValue)>, String> {
    let mut values = Vec::new();
    for v in &s.environment {
        values.push((
            v.name.clone(),
            if v.reference.is_empty() {
                SecretValue::new(String::new())
            } else {
                secret(data, Some(&v.reference))?.ok_or("variable OpenCode absente")?
            },
        ));
    }
    if let Some(value) = secret(data, s.password_ref.as_deref())? {
        values.push(("OPENCODE_PASSWORD".into(), value));
    }
    Ok(values)
}
pub fn random() -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| "générateur aléatoire indisponible")?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
fn put(vault: &Vault, value: String, created: &mut Vec<String>) -> Result<String, String> {
    if value.is_empty() {
        return Ok(String::new());
    }
    let reference = format!("opencode-native-{}", random()?);
    vault.put(&reference, &SecretValue::new(value))?;
    created.push(reference.clone());
    Ok(reference)
}
pub(super) fn check_server_url(value: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(value).map_err(|_| "URL de serveur invalide")?;
    if !["https", "http"].contains(&url.scheme())
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("URL de serveur HTTP(S) attendue, sans identifiants ni paramètres".into());
    }
    Ok(())
}

pub(super) fn record_pending(
    data: &Path,
    settings: &Settings,
    session: &str,
) -> Result<(), String> {
    if settings.server_url.is_empty() {
        return Ok(());
    }
    let _write = WRITE
        .lock()
        .map_err(|_| "configuration OpenCode verrouillée")?;
    let current = load(data)?;
    if settings.server_url != current.server_url || settings.password_ref != current.password_ref {
        return Err("le serveur OpenCode a changé avant le tour".into());
    }
    super::pending::record(data, &settings.server_url, session, None)
}

fn validate(update: &Update) -> Result<(), String> {
    if update.label.trim().is_empty()
        || update.label.len() > 128
        || update.binary_path.trim().is_empty()
        || update.binary_path.contains(['\0', '\n', '\r'])
    {
        return Err("nom ou chemin du binaire OpenCode invalide".into());
    }
    if !update.server_url.trim().is_empty() {
        check_server_url(update.server_url.trim())?;
    }
    let mut names = HashSet::new();
    if update.environment.len() > 64 || update.custom_models.len() > 256 {
        return Err("trop de variables ou de modèles".into());
    }
    for v in &update.environment {
        if v.name.is_empty()
            || v.name.len() > 128
            || !v
                .name
                .bytes()
                .enumerate()
                .all(|(i, b)| b == b'_' || b.is_ascii_alphabetic() || (i > 0 && b.is_ascii_digit()))
            || !names.insert(&v.name)
        {
            return Err("nom de variable invalide ou dupliqué".into());
        }
    }
    let mut ids = HashSet::new();
    for m in &update.custom_models {
        if !m.id.contains('/')
            || m.id.chars().any(char::is_whitespace)
            || m.name.trim().is_empty()
            || m.id.len() > 256
            || m.name.len() > 256
            || !ids.insert(&m.id)
            || m.context == Some(0)
        {
            return Err("modèle personnalisé invalide ou dupliqué".into());
        }
    }
    Ok(())
}
pub fn save(data: &Path, update: Update) -> Result<View, String> {
    validate(&update)?;
    let _write = WRITE
        .lock()
        .map_err(|_| "configuration OpenCode verrouillée")?;
    let old = load(data)?;
    let server_url = update.server_url.trim().trim_end_matches('/');
    if server_url != old.server_url {
        super::pending::check_endpoint(data, server_url)?;
    }
    let vault = Vault::for_machine(data);
    let mut created = Vec::new();
    let result = (|| {
        let password_ref = match update.server_password {
            Some(value) if value.is_empty() => None,
            Some(value) => Some(put(&vault, value, &mut created)?),
            None => old.password_ref.clone(),
        };
        let mut environment = Vec::new();
        for v in update.environment {
            let reference = match v.value {
                Some(value) => put(&vault, value, &mut created)?,
                None => old
                    .environment
                    .iter()
                    .find(|x| x.name == v.name)
                    .ok_or("valeur manquante pour une nouvelle variable")?
                    .reference
                    .clone(),
            };
            environment.push(Variable {
                name: v.name,
                reference,
            });
        }
        let next = Settings {
            enabled: update.enabled,
            label: update.label.trim().into(),
            binary_path: update.binary_path.trim().into(),
            server_url: server_url.into(),
            password_ref,
            environment,
            custom_models: update.custom_models,
        };
        let mut tmp = tempfile::NamedTempFile::new_in(data).map_err(|e| e.to_string())?;
        termorcharness_platform::restrict_file(tmp.path()).map_err(|e| e.to_string())?;
        use std::io::Write;
        tmp.write_all(&serde_json::to_vec_pretty(&next).map_err(|e| e.to_string())?)
            .map_err(|e| e.to_string())?;
        tmp.as_file().sync_all().map_err(|e| e.to_string())?;
        tmp.persist(data.join(FILE)).map_err(|e| e.to_string())?;
        Ok(next)
    })();
    match result {
        Ok(next) => {
            let kept: HashSet<_> = next
                .environment
                .iter()
                .map(|v| v.reference.as_str())
                .chain(next.password_ref.as_deref())
                .collect();
            for r in old
                .environment
                .iter()
                .map(|v| v.reference.as_str())
                .chain(old.password_ref.as_deref())
            {
                if !r.is_empty() && !kept.contains(r) {
                    vault.remove(r)?;
                }
            }
            Ok(view(next))
        }
        Err(error) => {
            for r in created {
                if let Err(e) = vault.remove(&r) {
                    eprintln!("[termorcharness] nettoyage coffre OpenCode : {e}")
                }
            }
            Err(error)
        }
    }
}
impl HarnessHost {
    pub fn opencode_settings(&self) -> Result<View, String> {
        Ok(view(load(&self.ready_ref()?.data_dir)?))
    }
    pub fn opencode_settings_save(&self, update: Update) -> Result<View, String> {
        let sessions = self.sessions()?;
        if sessions.values().any(|s| {
            let v = s.view();
            v.engine == "opencode"
                && matches!(
                    v.state,
                    crate::hub::TaskState::Starting | crate::hub::TaskState::Running
                )
        }) {
            return Err(
                "attends la fin du tour OpenCode avant de modifier sa configuration".into(),
            );
        }
        save(&self.ready_ref()?.data_dir, update)
    }
}

pub fn profile(settings: &Settings) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut environment = settings.environment.clone();
    environment.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(
                &settings.binary_path,
                &settings.server_url,
                &settings.password_ref,
                environment
            ))
            .map_err(|_| "profil OpenCode illisible")?
        )
    ))
}
