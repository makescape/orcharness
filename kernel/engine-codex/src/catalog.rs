//! The model catalog of the account, read without any inference.

use crate::config::{run_bounded, write_private, CodexConfig};
use orcharness_kernel_core::engine::{
    AutoCompact, CompactionControl, ContextOptions, EngineError, FastTier, ModelChoice, ModelInfo,
};
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Model catalog written in the engine's home with orcharness's tool restrictions.
pub const MODEL_CATALOG_FILE: &str = "orcharness-model-catalog.json";

pub(crate) const SEND_MESSAGE_TO_USER_ASYNC: &str = "send_message_to_user_async";

/// Where the Codex CLI keeps the catalog of its account.
const CLI_CATALOG_FILE: &str = "models_cache.json";

/// `ultra` delegates to sub-agents, which orcharness turns off (`write_model_catalog`).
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
            let window = model["context_window"]
                .as_u64()
                .filter(|n| *n > 0 && *n <= i64::MAX as u64);
            let maximum = model["max_context_window"]
                .as_u64()
                .filter(|n| *n <= i64::MAX as u64);
            let percent = model["effective_context_window_percent"]
                .as_u64()
                .filter(|n| (1..=100).contains(n))
                .map(|n| n as u8);
            Some(ModelInfo {
                resolved_id: None,
                release_date: None,
                context_options: ContextOptions {
                    context_windows: match (window, maximum) {
                        (Some(n), Some(max)) if max > n => vec![n, max],
                        _ => Vec::new(),
                    },
                    effective_context_window_percent: percent,
                    auto_compact: window.map(|_| CompactionControl::Thread),
                },
                context_window: window,
                modes: vec![
                    PermissionMode::Plan,
                    PermissionMode::Auto,
                    PermissionMode::Full,
                ],
                id: text("slug")?,
                name: text("display_name")?,
                description: text("description").unwrap_or_default(),
                input_modalities: model["input_modalities"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|kind| kind.as_str().map(str::to_owned))
                    .collect(),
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
    /// Validate against the same restricted catalog given to this app-server.
    /// Reading it never starts the CLI or requests a model list over the network.
    pub(crate) fn context_config(
        &self,
        choice: &ModelChoice,
        runtime: bool,
    ) -> Result<Value, EngineError> {
        let context = choice.model_context;
        let mut settings = json!({});
        if runtime {
            settings["model_auto_compact_token_limit"] = json!(i64::MAX);
        }
        if context.is_default() {
            return Ok(settings);
        }
        context.validate()?;
        let unavailable = || EngineError("context setting unavailable for this Codex model".into());
        let bytes =
            std::fs::read(self.codex_home.join(MODEL_CATALOG_FILE)).map_err(|_| unavailable())?;
        let catalog: Value = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
        let id = choice.model.as_ref().or(self.model.as_ref());
        let model = listed_models(&catalog)
            .into_iter()
            .find(|m| id.is_none_or(|id| m.id == *id))
            .ok_or_else(unavailable)?;
        let mut window = model.context_window.ok_or_else(unavailable)?;
        if let Some(selected) = context.window {
            if !model.context_options.context_windows.contains(&selected) {
                return Err(unavailable());
            }
            settings["model_context_window"] = json!(selected);
            window = selected;
        }
        let usable = model
            .context_options
            .effective_context_window_percent
            .map_or(window, |pct| window.saturating_mul(u64::from(pct)) / 100);
        if !matches!(context.auto_compact, AutoCompact::Auto) {
            let limit = context
                .auto_compact
                .threshold(usable, 70)
                .ok_or_else(unavailable)?;
            if limit > usable {
                return Err(unavailable());
            }
            if !runtime {
                settings["model_auto_compact_token_limit"] = json!(limit);
            }
        }
        Ok(settings)
    }

    /// The tokens a conversation may hold on this model, by the catalog given to the app-server;
    /// `None` when it does not say.
    pub(crate) fn usable_window(&self, model: &str, selected: Option<u64>) -> Option<u64> {
        let bytes = std::fs::read(self.codex_home.join(MODEL_CATALOG_FILE)).ok()?;
        let catalog: Value = serde_json::from_slice(&bytes).ok()?;
        let model = listed_models(&catalog)
            .into_iter()
            .find(|m| m.id == model)?;
        let window = selected.or(model.context_window)?;
        let percent = model.context_options.effective_context_window_percent;
        Some(percent.map_or(window, |pct| window.saturating_mul(u64::from(pct)) / 100))
    }

    /// Whether `model` listens, by the catalog given to the app-server. Another one takes a sound
    /// without a word and answers as if it was not there.
    pub(crate) fn hears(&self, model: &str) -> bool {
        std::fs::read(self.codex_home.join(MODEL_CATALOG_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .is_some_and(|catalog| {
                listed_models(&catalog)
                    .iter()
                    .any(|m| m.id == model && m.input_modalities.iter().any(|kind| kind == "audio"))
            })
    }

    /// The models Codex lists to a user, in its order.
    pub fn models(&self) -> std::io::Result<Vec<ModelInfo>> {
        Ok(listed_models(&self.catalog()?))
    }

    /// Codex's catalog: the one of the account, when it can be had.
    fn catalog(&self) -> std::io::Result<Value> {
        if let Some(catalog) = self.cli_catalog() {
            return Ok(catalog);
        }
        self.debug_models(&["debug", "models"])
    }

    fn debug_models(&self, args: &[&str]) -> std::io::Result<Value> {
        let command = self.base_command(args)?;
        let output = run_bounded(command, self.request_timeout)?;
        serde_json::from_slice(&output)
            .map_err(|e| std::io::Error::other(format!("Codex model catalog unreadable: {e}")))
    }

    /// On the CLI's login, `codex_home` has no catalog of its own at first: `debug models`
    /// falls back there on the list bundled in the binary, which lacks models of the
    /// account. The CLI keeps the account's catalog in its cache, without any
    /// credential. The desktop and CLI may write it with different versions.
    fn cli_catalog(&self) -> Option<Value> {
        if !self.on_cli && self.codex_home.join("auth.json").exists() {
            return None;
        }
        let text = std::fs::read(self.cli_home.as_deref()?.join(CLI_CATALOG_FILE)).ok()?;
        let catalog: Value = serde_json::from_slice(&text).ok()?;
        let version = catalog["client_version"].as_str()?;
        let models = catalog["models"].as_array().filter(|m| !m.is_empty())?;
        if self.accepts(Some(version)) {
            return Some(catalog);
        }

        // Let the selected binary parse a foreign catalog before using it for
        // either the picker or a turn. Never grant the sandbox the CLI home.
        if listed_models(&catalog).is_empty() {
            return None;
        }
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = self
            .codex_home
            .join(format!(".models-{}-{id}.json", std::process::id()));
        std::fs::create_dir_all(&self.codex_home).ok()?;
        orcharness_kernel_platform::restrict_dir(&self.codex_home).ok()?;
        write_private(&path, &serde_json::to_vec(&json!({"models":models})).ok()?).ok()?;
        let option = format!("model_catalog_json={}", json!(path));
        let result = self.debug_models(&["debug", "models", "-c", &option]);
        let _ = std::fs::remove_file(path);
        result
            .ok()
            .filter(|parsed| !listed_models(parsed).is_empty())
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
        // Unless orcharness runs that version, the machine's being supported (DEV-ESC-82).
        config.accepted_versions = vec!["0.0.1".into()];
        assert!(config.cli_catalog().is_some());
        config.accepted_versions = vec![CODEX_VERSION.into()];

        // An account of orcharness's own refreshes its catalog by itself.
        write(CODEX_VERSION);
        std::fs::write(home.join("auth.json"), "{}").unwrap();
        assert!(config.cli_catalog().is_none());
    }

    #[test]
    #[cfg(unix)]
    fn a_different_cache_writer_needs_a_readable_catalog_not_a_binary_upgrade() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.cli_home = Some(dir.path().to_owned());
        let script = dir.path().join("debug-models");
        config.program = vec!["/bin/sh".into(), script.clone().into_os_string()];
        let cache = json!({"client_version":"0.177.4","models":[{
            "slug":"new-model","display_name":"New","visibility":"list",
            "default_reasoning_level":"medium",
            "supported_reasoning_levels":[{"effort":"medium"},{"effort":"ultra"},{"effort":"persistent"}]
        }]});
        std::fs::write(dir.path().join(CLI_CATALOG_FILE), cache.to_string()).unwrap();
        std::fs::write(
            &script,
            r#"
            [ "$1 $2 $3" = "debug models -c" ] || exit 1
            path=$(printf '%s' "$4" | cut -d '"' -f 2)
            cat "$path"
        "#,
        )
        .unwrap();
        let models = config.models().unwrap();
        assert_eq!(models[0].efforts, ["medium", "persistent"]);
        assert_eq!(models[0].default_effort.as_deref(), Some("medium"));
        let path = config.write_model_catalog().unwrap();
        let parsed: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(parsed["models"][0]["multi_agent_version"], "disabled");
        assert!(!config.accepts(Some("0.177.4")));
        std::fs::write(
            &script,
            r#"
            [ "$#" = 2 ] || exit 1
            echo '{"models":[{"slug":"bundled","display_name":"Fallback","visibility":"list"}]}'
        "#,
        )
        .unwrap();
        assert_eq!(config.models().unwrap()[0].id, "bundled");
        assert!(std::fs::read_dir(&config.codex_home).unwrap().all(|e| !e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".models-")));
    }

    #[test]
    fn context_controls_use_the_account_catalog_and_only_one_compactor() {
        let dir = tempfile::tempdir().unwrap();
        let config = CodexConfig::isolated(dir.path());
        std::fs::create_dir_all(&config.codex_home).unwrap();
        let catalog = json!({"models":[
            {"slug":"a","display_name":"A","visibility":"list","context_window":272000,
                "max_context_window":872000,"effective_context_window_percent":95},
            {"slug":"b","display_name":"B","visibility":"list","context_window":200000}
        ]});
        std::fs::write(
            config.codex_home.join(MODEL_CATALOG_FILE),
            catalog.to_string(),
        )
        .unwrap();
        let models = listed_models(&catalog);
        assert_eq!(models[0].context_options.context_windows, [272000, 872000]);
        assert!(models[1].context_options.context_windows.is_empty());
        let mut choice = ModelChoice {
            model: Some("a".into()),
            ..Default::default()
        };
        assert_eq!(config.context_config(&choice, false).unwrap(), json!({}));
        choice.model_context.window = Some(872000);
        choice.model_context.auto_compact = AutoCompact::Percent(80);
        assert_eq!(
            config.context_config(&choice, false).unwrap(),
            json!({
                "model_context_window":872000,"model_auto_compact_token_limit":662720
            })
        );
        assert_eq!(
            config.context_config(&choice, true).unwrap(),
            json!({
                "model_context_window":872000,"model_auto_compact_token_limit":i64::MAX
            })
        );
        choice.model_context.auto_compact = AutoCompact::Tokens(860000);
        assert!(config.context_config(&choice, false).is_err());
        choice.model_context.auto_compact = AutoCompact::Auto;
        choice.model = Some("b".into());
        assert!(config.context_config(&choice, false).is_err());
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
