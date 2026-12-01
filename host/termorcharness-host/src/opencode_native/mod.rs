//! Native OpenCode 2 provider: the user's CLI profile, local or configured HTTP server.
mod continuation;
mod engine;
#[cfg(test)]
pub(crate) use engine::can_leave;
pub mod forms;
mod ledger;
pub(crate) mod pending;
pub(crate) mod server;
pub mod settings;
mod stream;
use crate::{
    accounts::{AccountView, ConfiguredView, RuntimeView},
    engines::{Connection, EngineIdentity},
};
use serde_json::Value;
use std::path::Path;
use termorcharness_core::{
    engine::{Engine, ModelInfo},
    permissions::PermissionMode,
};
pub fn connect(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let notes = at.notes.as_deref().map(|notes| {
        notes
            .lines()
            .filter(|line| {
                ![
                    PermissionMode::Plan,
                    PermissionMode::Ask,
                    PermissionMode::Auto,
                    PermissionMode::Full,
                ]
                .iter()
                .any(|mode| *line == mode.engine_note())
            })
            .collect::<Vec<_>>()
            .join("\n")
    });
    Ok(Box::new(engine::Native::new(
        at.data_dir,
        at.worktree,
        notes.as_deref().filter(|s| !s.is_empty()),
    )?))
}
pub fn models(_identity: &EngineIdentity, data: &Path) -> Result<Vec<ModelInfo>, String> {
    let settings = settings::load(data)?;
    let server = server::Server::acquire(data, &settings)?;
    let cwd = data.join("native-opencode/catalog");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let response = server.call(
        reqwest::Method::GET,
        &server::Server::location("/api/model", &cwd),
        None,
    )?;
    let mut models = parse_models(&response)?;
    for model in settings.custom_models {
        if models.iter().any(|m| m.id == model.id) {
            continue;
        }
        models.push(ModelInfo {
            id: model.id,
            name: model.name,
            description: model
                .context
                .map(|n| format!("Contexte : {n} tokens"))
                .unwrap_or_default(),
            efforts: Vec::new(),
            default_effort: None,
            fast: None,
            modes: modes(),
        });
    }
    Ok(models)
}
fn modes() -> Vec<PermissionMode> {
    vec![
        PermissionMode::Plan,
        PermissionMode::Ask,
        PermissionMode::Auto,
        PermissionMode::Full,
    ]
}
fn parse_models(value: &Value) -> Result<Vec<ModelInfo>, String> {
    let entries = value["data"]
        .as_array()
        .ok_or("catalogue natif OpenCode sans liste")?;
    entries
        .iter()
        .filter(|m| m["enabled"] != false && m["capabilities"]["tools"] != false)
        .map(|m| {
            let provider = m["providerID"]
                .as_str()
                .ok_or("modèle OpenCode sans fournisseur")?;
            let id = m["id"].as_str().ok_or("modèle OpenCode sans identifiant")?;
            Ok(ModelInfo {
                id: format!("{provider}/{id}"),
                name: m["name"].as_str().unwrap_or(id).into(),
                description: m["limit"]["context"]
                    .as_u64()
                    .map(|n| format!("Contexte : {n} tokens"))
                    .unwrap_or_default(),
                efforts: m["variants"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v["id"].as_str().map(str::to_owned))
                    .collect(),
                default_effort: None,
                fast: None,
                modes: modes(),
            })
        })
        .collect()
}
pub fn account(data: &Path) -> Result<AccountView, String> {
    let settings = settings::load(data)?;
    let base = AccountView::failed("opencode", String::new());
    if !settings.enabled {
        return Ok(AccountView {
            error: None,
            note: Some("Désactivé".into()),
            connections: Some(Vec::new()),
            ..base
        });
    }
    let server = server::Server::acquire(data, &settings)?;
    let info = server.call(reqwest::Method::GET, "/api/info", None)?;
    let cwd = data.join("native-opencode/catalog");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let providers = server.call(
        reqwest::Method::GET,
        &server::Server::location("/api/provider", &cwd),
        None,
    )?;
    let ids = providers["data"]
        .as_array()
        .ok_or("liste native OpenCode de fournisseurs illisible")?
        .iter()
        .filter_map(|p| p["id"].as_str().map(str::to_owned))
        .collect();
    Ok(AccountView {
        connected: true,
        observed_at_ms: Some(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as i64,
        ),
        live: true,
        error: None,
        connections: Some(Vec::new()),
        configured: Some(ConfiguredView {
            providers: ids,
            file: if settings.server_url.is_empty() {
                "Configuration habituelle d’OpenCode sur cette machine".into()
            } else {
                "Configuration du serveur OpenCode sélectionné".into()
            },
        }),
        runtime: RuntimeView {
            state: "ready",
            found: info["version"].as_str().map(str::to_owned),
            expected: "2.x",
            install_command: None,
        },
        ..base
    })
}

impl crate::HarnessHost {
    pub fn engine_descriptors(&self) -> Result<Value, String> {
        let ready = self.ready_ref()?;
        // An entry whose gate is off is neither listed nor offered.
        let open: Vec<_> = crate::engines::descriptors()
            .iter()
            .filter(|entry| entry.is_open(&ready.flags))
            .collect();
        let mut result = serde_json::to_value(open).map_err(|e| e.to_string())?;
        let data = &ready.data_dir;
        for entry in result
            .as_array_mut()
            .ok_or("registre des moteurs illisible")?
        {
            if entry["native"] == true {
                match settings::load(data) {
                    Ok(settings) => {
                        entry["enabled"] = Value::Bool(settings.enabled);
                        entry["name"] = Value::String(settings.label);
                    }
                    Err(_) => entry["enabled"] = Value::Bool(false),
                }
            }
        }
        crate::providers::declarative::describe(data, &mut result)?;
        crate::providers::drivers::describe(data, &mut result)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests;
