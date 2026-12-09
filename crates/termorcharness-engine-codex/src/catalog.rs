//! The model catalog of the account, read without any inference.

use crate::config::{run_bounded, write_private, CodexConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use termorcharness_core::engine::{FastTier, ModelInfo};
use termorcharness_core::permissions::PermissionMode;

/// Model catalog written in the engine's home with termorcharness's tool restrictions.
pub const MODEL_CATALOG_FILE: &str = "termorcharness-model-catalog.json";

pub(crate) const SEND_MESSAGE_TO_USER_ASYNC: &str = "send_message_to_user_async";

/// Where the Codex CLI keeps the catalog of its account.
const CLI_CATALOG_FILE: &str = "models_cache.json";

/// `ultra` delegates to sub-agents, which termorcharness turns off (`write_model_catalog`).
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
        serde_json::from_slice(&output)
            .map_err(|e| std::io::Error::other(format!("Codex model catalog unreadable: {e}")))
    }

    /// With a borrowed login, `codex_home` has no account: `debug models` falls
    /// back there on the list bundled in the binary, which lacks models of the
    /// account. The CLI keeps the account's catalog in its cache, without any
    /// credential. Another version than the ones termorcharness drives may not read it: it is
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

    /// Applies the tool restrictions to each model; the catalog is rewritten at each start.
    pub fn write_model_catalog(&self) -> std::io::Result<PathBuf> {
        self.write_restricted_catalog(&self.codex_home, false)
    }

    pub(crate) fn write_search_model_catalog(&self, directory: &Path) -> std::io::Result<PathBuf> {
        self.write_restricted_catalog(directory, true)
    }

    fn write_restricted_catalog(&self, directory: &Path, search: bool) -> std::io::Result<PathBuf> {
        let mut catalog = self.catalog()?;
        let models = catalog
            .get_mut("models")
            .and_then(Value::as_array_mut)
            .filter(|models| !models.is_empty())
            .ok_or_else(|| std::io::Error::other("Codex model catalog empty"))?;
        for model in models {
            let model = model
                .as_object_mut()
                .ok_or_else(|| std::io::Error::other("Codex model catalog: invalid entry"))?;
            model.insert("multi_agent_version".into(), json!("disabled"));
            model.remove("multi_agent_reasoning_effort");
            if search {
                // Model metadata takes precedence over feature flags for Code Mode.
                model.insert("tool_mode".into(), json!("direct"));
                model.remove("apply_patch_tool_type");
                // Responses Lite substitutes web.run (open, click, etc.) for hosted search.
                model.insert("use_responses_lite".into(), json!(false));
            }
            if let Some(tools) = model
                .get_mut("experimental_supported_tools")
                .and_then(Value::as_array_mut)
            {
                if search {
                    // These model opt-ins only read the clock or ask the client.
                    tools.retain(|tool| {
                        matches!(tool.as_str(), Some("clock" | "request_user_input_async"))
                    });
                } else {
                    // Codex advertises async messaging if either the feature or the model enables it.
                    tools.retain(|tool| tool.as_str() != Some(SEND_MESSAGE_TO_USER_ASYNC));
                }
            }
        }
        write_private(
            &directory.join(MODEL_CATALOG_FILE),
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
            let catalog = json!({ "client_version": version, "models": [{ "slug": "account" }] });
            std::fs::write(cli.join(CLI_CATALOG_FILE), catalog.to_string()).unwrap();
        };

        write(CODEX_VERSION);
        assert_eq!(
            config.cli_catalog().unwrap()["models"][0]["slug"],
            "account"
        );

        // Another version may not read it: its own list is safer.
        write("0.0.1");
        assert!(config.cli_catalog().is_none());
        // Unless termorcharness runs that version, the machine's being supported (DEV-ESC-82).
        config.accepted_versions = vec!["0.0.1".into()];
        assert!(config.cli_catalog().is_some());
        config.accepted_versions = vec![CODEX_VERSION.into()];

        // An account of termorcharness's own refreshes its catalog by itself.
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

    #[test]
    fn model_catalog_and_flags_both_disable_async_user_messaging() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        std::fs::create_dir_all(&config.codex_home).unwrap();
        let cli = dir.path().join("cli");
        std::fs::create_dir_all(&cli).unwrap();
        config.cli_home = Some(cli.clone());
        std::fs::write(
            cli.join(CLI_CATALOG_FILE),
            json!({
                "client_version": CODEX_VERSION,
                "models": [
                    { "slug": "first", "experimental_supported_tools": [
                        SEND_MESSAGE_TO_USER_ASYNC, "request_user_input_async", "unknown_tool"
                    ], "tool_mode": "code_mode_only", "use_responses_lite": true,
                       "apply_patch_tool_type": "freeform" },
                    { "slug": "second" }
                ]
            })
            .to_string(),
        )
        .unwrap();

        let overrides = config.overrides().unwrap();
        assert!(overrides
            .windows(2)
            .any(|args| { args[0] == "--disable" && args[1] == SEND_MESSAGE_TO_USER_ASYNC }));
        let catalog: Value = serde_json::from_slice(
            &std::fs::read(config.codex_home.join(MODEL_CATALOG_FILE)).unwrap(),
        )
        .unwrap();
        assert_eq!(
            catalog["models"][0]["experimental_supported_tools"],
            json!(["request_user_input_async", "unknown_tool"])
        );
        assert!(catalog["models"][1]
            .get("experimental_supported_tools")
            .is_none());
        assert_eq!(catalog["models"][0]["tool_mode"], "code_mode_only");
        assert_eq!(catalog["models"][0]["apply_patch_tool_type"], "freeform");
        assert_eq!(catalog["models"][0]["use_responses_lite"], true);

        let search_catalog = config.write_search_model_catalog(dir.path()).unwrap();
        let search: Value =
            serde_json::from_slice(&std::fs::read(search_catalog).unwrap()).unwrap();
        let model = &search["models"][0];
        assert_eq!(model["tool_mode"], "direct");
        assert!(model.get("apply_patch_tool_type").is_none());
        assert_eq!(model["use_responses_lite"], false);
        assert_eq!(model["multi_agent_version"], "disabled");
        assert_eq!(
            model["experimental_supported_tools"],
            json!(["request_user_input_async"])
        );
    }
}
