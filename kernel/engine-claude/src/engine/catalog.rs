//! The models Claude Code declares, nothing sent to a model.
use super::err;
use super::mcp::answer_outside_turn;
use crate::stream::ClaudeProcess;
use crate::{ClaudeConfig, Mode, MCP_SERVER};
use orcharness_kernel_core::engine::{EngineError, FastTier, ModelInfo};
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// Claude Code has one fast mode: it needs no name of its own.
pub(super) const FAST_MODE: &str = "fast";

/// The choice Claude Code keeps for itself, first of its catalog.
pub(super) const DEFAULT_MODEL: &str = "default";

pub(super) fn model_resolutions(initialized: &Value) -> BTreeMap<String, String> {
    initialized["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let value = model["value"].as_str()?;
            let resolved = model["resolvedModel"]
                .as_str()
                .filter(|id| !id.is_empty())?;
            Some((value.to_owned(), resolved.to_owned()))
        })
        .collect()
}

/// The model `chosen` runs on (`None`: the default one): what the catalog says of it, or the
/// name itself when it is a model's own. Anything else is unknown.
pub(super) fn resolved_model(
    catalog: &BTreeMap<String, String>,
    chosen: Option<&str>,
) -> Option<String> {
    let name = chosen.unwrap_or(DEFAULT_MODEL);
    let own = || name.starts_with("claude-").then(|| name.to_owned());
    catalog.get(name).cloned().or_else(own)
}

fn default_effort(model: &Value, levels: &[String]) -> Option<String> {
    let id = model["resolvedModel"]
        .as_str()
        .or_else(|| model["value"].as_str())?;
    // https://code.claude.com/docs/en/model-config#adjust-effort-level
    // Dated IDs and long-context variants retain the effort of their model family.
    let base = id.split('[').next().unwrap_or(id);
    let is_model = |name: &str| {
        base == name
            || base.strip_prefix(name).is_some_and(|suffix| {
                suffix
                    .strip_prefix('-')
                    .is_some_and(|date| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit()))
            })
    };
    let effort = if [
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
    ]
    .into_iter()
    .any(is_model)
    {
        "medium"
    } else if is_model("claude-opus-4-7") {
        "xhigh"
    } else {
        "high"
    };
    levels
        .iter()
        .find(|level| level.as_str() == effort)
        .cloned()
}

fn catalog_model(model: &Value) -> Option<ModelInfo> {
    let text = |key: &str| model[key].as_str().map(str::to_owned);
    let efforts: Vec<String> = model["supportedEffortLevels"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|level| level.as_str().map(str::to_owned))
        .collect();
    Some(ModelInfo {
        input_modalities: Vec::new(),
        resolved_id: text("resolvedModel"),
        release_date: None,
        context_options: Default::default(),
        context_window: None,
        id: text("value")?,
        name: text("displayName")?,
        description: text("description").unwrap_or_default(),
        default_effort: default_effort(model, &efforts),
        efforts,
        fast: (model["supportsFastMode"] == true).then(|| FastTier {
            id: FAST_MODE.into(),
            description: "Requires usage credits".into(),
        }),
        modes: if model["supportsAutoMode"] == true {
            vec![
                PermissionMode::Plan,
                PermissionMode::Auto,
                PermissionMode::Full,
            ]
        } else {
            vec![PermissionMode::Plan, PermissionMode::Full]
        },
    })
}

/// The models Claude Code offers, as it answers `initialize`: no turn, no inference.
pub fn models(config: ClaudeConfig, cwd: &Path) -> Result<Vec<ModelInfo>, EngineError> {
    let command = config
        .agent_command(cwd, config.request_timeout)
        .map_err(err)?;
    let mut process = ClaudeProcess::spawn(command).map_err(err)?;
    let mut request = json!({ "subtype": "initialize" });
    if config.mode == Mode::Orcharness {
        request["sdkMcpServers"] = json!([MCP_SERVER]);
    }
    let answer = process
        .control(
            request,
            config.request_timeout,
            &mut answer_outside_turn(config.capabilities.clone()),
        )
        .map_err(err)?;
    let models = answer["models"].as_array().map_or(&[][..], Vec::as_slice);
    Ok(models.iter().filter_map(catalog_model).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_keeps_each_model_and_its_efforts() {
        let model = json!({ "value": "opus", "displayName": "Opus", "description": "d",
            "supportedEffortLevels": ["low", "max"] });
        let info = catalog_model(&model).unwrap();
        assert_eq!((info.id.as_str(), info.name.as_str()), ("opus", "Opus"));
        assert_eq!(info.efforts, ["low", "max"]);
        assert!(!info.modes.contains(&PermissionMode::Auto));
        let auto =
            catalog_model(&json!({ "value": "o", "displayName": "O", "supportsAutoMode": true }));
        assert!(auto.unwrap().modes.contains(&PermissionMode::Auto));
        assert!(catalog_model(&json!({ "displayName": "no value" })).is_none());
    }

    #[test]
    fn an_alias_resolves_to_the_model_the_catalog_names() {
        let models = model_resolutions(&json!({ "models": [
            { "value": "default", "resolvedModel": "claude-sonnet-5-6" },
            { "value": "opus", "resolvedModel": "claude-opus-5-6[1m]" },
            { "value": "later" },
        ]}));
        let resolved = |chosen| resolved_model(&models, chosen);
        assert_eq!(resolved(Some("opus")).unwrap(), "claude-opus-5-6[1m]");
        assert_eq!(resolved(None).unwrap(), "claude-sonnet-5-6");
        assert_eq!(
            resolved(Some("claude-haiku-5-5")).unwrap(),
            "claude-haiku-5-5"
        );
        assert_eq!(resolved(Some("later")), None);
        assert_eq!(resolved_model(&BTreeMap::new(), Some("opus")), None);
    }

    #[test]
    fn default_effort_uses_the_resolved_model_and_only_an_offered_level() {
        // The default row uses Claude Code 2.1.337's initialize format.
        // https://code.claude.com/docs/en/model-config#adjust-effort-level
        let levels = ["low", "medium", "high", "xhigh", "max"];
        for (alias, model, expected) in [
            ("default", "claude-opus-5-5", "medium"),
            ("opus", "claude-opus-5-5[1m]", "medium"),
            ("fable", "claude-fable-5-2", "medium"),
            ("sonnet", "claude-sonnet-5-5-20261127", "medium"),
            ("haiku", "claude-haiku-5-5", "medium"),
            ("opus", "claude-opus-4-7", "xhigh"),
            ("opus", "claude-opus-4-8", "high"),
        ] {
            let row = json!({"value": alias, "displayName": alias, "resolvedModel": model,
                "supportedEffortLevels": levels});
            assert_eq!(
                catalog_model(&row).unwrap().default_effort.as_deref(),
                Some(expected),
                "{row}"
            );
        }
        let row = json!({"value":"plain", "displayName":"plain"});
        assert_eq!(catalog_model(&row).unwrap().default_effort, None);
        let row = json!({"value":"claude-opus-4-7", "displayName":"Opus 4.7", "supportedEffortLevels":["low", "medium"]});
        assert_eq!(catalog_model(&row).unwrap().default_effort, None);
    }
}
