//! The model catalog of the account, read without any inference.

use crate::config::{run_bounded, write_private, CodexConfig};
use escape_core::engine::{FastTier, ModelInfo};
use escape_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Model catalog written by escape in CODEX_HOME: Codex's own catalog with
/// `multi_agent_version` disabled. `--disable multi_agent` leaves the
/// `collaboration` tools (`spawn_agent`…) to every model the catalog marks v1/v2.
pub const MODEL_CATALOG_FILE: &str = "escape-model-catalog.json";

/// Where the Codex CLI keeps the catalog of its account.
const CLI_CATALOG_FILE: &str = "models_cache.json";

/// `ultra` delegates to sub-agents, which escape turns off (`write_model_catalog`).
const DELEGATING_EFFORT: &str = "ultra";

/// The first tier Codex offers on top of the standard speed (`service_tiers`).
fn fast_tier(model: &Value) -> Option<FastTier> {
    let tier = model["service_tiers"].as_array()?.first()?;
    Some(FastTier {
        id: tier["id"].as_str()?.to_owned(),
        description: tier["description"].as_str().unwrap_or_default().to_owned(),
    })
}

fn listed_models(catalog: &Value) -> Vec<ModelInfo> {
    let models = catalog["models"].as_array().map_or(&[][..], Vec::as_slice);
    models
        .iter()
        .filter(|model| model["visibility"] == "list")
        .filter_map(|model| {
            let text = |key: &str| model[key].as_str().map(str::to_owned);
            let levels = model["supported_reasoning_levels"].as_array();
            let efforts = levels.map_or(&[][..], Vec::as_slice).iter();
            Some(ModelInfo {
                modes: vec![
                    PermissionMode::Plan,
                    PermissionMode::Ask,
                    PermissionMode::Auto,
                    PermissionMode::Full,
                ],
                id: text("slug")?,
                name: text("display_name")?,
                description: text("description").unwrap_or_default(),
                efforts: efforts
                    .filter_map(|level| level["effort"].as_str())
                    .filter(|effort| *effort != DELEGATING_EFFORT)
                    .map(str::to_owned)
                    .collect(),
                default_effort: text("default_reasoning_level"),
                fast: fast_tier(model),
            })
        })
        .collect()
}

impl CodexConfig {
    /// The models Codex lists to a user, in its order.
    pub fn models(&self) -> std::io::Result<Vec<ModelInfo>> {
        Ok(listed_models(&self.catalog()?))
    }

    /// Codex's catalog: the one of the account, when it can be had.
    fn catalog(&self) -> std::io::Result<Value> {
        if let Some(catalog) = self.cli_catalog() {
            return Ok(catalog);
        }
        let command = self.base_command(&["debug", "models"])?;
        let output = run_bounded(command, self.request_timeout)?;
        serde_json::from_slice(&output).map_err(|e| {
            std::io::Error::other(format!("catalogue des modèles Codex illisible : {e}"))
        })
    }

    /// With a borrowed login, `codex_home` has no account: `debug models` falls
    /// back there on the list bundled in the binary, which lacks models of the
    /// account. The CLI keeps the account's catalog in its cache, without any
    /// credential. Another version than the ones escape drives may not read it: it is
    /// then left aside.
    fn cli_catalog(&self) -> Option<Value> {
        if self.codex_home.join("auth.json").exists() {
            return None;
        }
        let text = std::fs::read(self.cli_home.as_deref()?.join(CLI_CATALOG_FILE)).ok()?;
        let catalog: Value = serde_json::from_slice(&text).ok()?;
        let usable = self.accepts(catalog["client_version"].as_str())
            && catalog["models"].as_array().is_some_and(|m| !m.is_empty());
        usable.then_some(catalog)
    }

    /// Writes Codex's own model catalog (`codex debug models`) with multi-agent
    /// disabled for every model; the catalog is rewritten at each start.
    pub fn write_model_catalog(&self) -> std::io::Result<PathBuf> {
        let mut catalog = self.catalog()?;
        let models = catalog
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .filter(|models| !models.is_empty())
            .ok_or_else(|| std::io::Error::other("catalogue des modèles Codex vide"))?;
        for model in models {
            let model = model.as_object_mut().ok_or_else(|| {
                std::io::Error::other("catalogue des modèles Codex : entrée invalide")
            })?;
            model.insert("multi_agent_version".into(), json!("disabled"));
            model.remove("multi_agent_reasoning_effort");
        }
        write_private(
            &self.codex_home.join(MODEL_CATALOG_FILE),
            &serde_json::to_vec(&catalog)?,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::CODEX_VERSION;

    #[test]
    fn a_borrowed_login_lists_the_catalog_of_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let (home, cli) = (dir.path().join("home"), dir.path().join("cli"));
        std::fs::create_dir_all(&cli).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.codex_home = home.clone();
        config.cli_home = Some(cli.clone());
        let write = |version: &str| {
            let catalog = json!({ "client_version": version, "models": [{ "slug": "compte" }] });
            std::fs::write(cli.join(CLI_CATALOG_FILE), catalog.to_string()).unwrap();
        };

        write(CODEX_VERSION);
        assert_eq!(config.cli_catalog().unwrap()["models"][0]["slug"], "compte");

        // Another version may not read it: its own list is safer.
        write("0.0.1");
        assert!(config.cli_catalog().is_none());
        // Unless escape runs that version, the machine's being supported (DEV-ESC-82).
        config.accepted_versions = vec!["0.0.1".into()];
        assert!(config.cli_catalog().is_some());
        config.accepted_versions = vec![CODEX_VERSION.into()];

        // An account of escape's own refreshes its catalog by itself.
        write(CODEX_VERSION);
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        assert!(config.cli_catalog().is_none());
    }

    #[test]
    fn only_listed_models_are_offered_without_delegation() {
        let catalog = json!({ "models": [
            { "slug": "a", "display_name": "A", "visibility": "list", "default_reasoning_level": "low",
              "supported_reasoning_levels": [{ "effort": "low" }, { "effort": "ultra" }],
              "service_tiers": [{ "id": "priority", "name": "Fast", "description": "2x speed" }] },
            { "slug": "hidden", "display_name": "H", "visibility": "hide" },
        ] });
        let models = listed_models(&catalog);
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "a");
        assert_eq!(models[0].efforts, ["low"]);
        assert_eq!(models[0].default_effort.as_deref(), Some("low"));
    }
}
