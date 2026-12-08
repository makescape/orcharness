//! The models Claude Code declares, nothing sent to a model.
use super::err;
use super::mcp::answer_outside_turn;
use crate::stream::ClaudeProcess;
use crate::{ClaudeConfig, Mode, MCP_SERVER};
use serde_json::{json, Value};
use std::path::Path;
use termorcharness_core::engine::{EngineError, FastTier, ModelInfo};
use termorcharness_core::permissions::PermissionMode;

/// Claude Code has one fast mode: it needs no name of its own.
const FAST_MODE: &str = "fast";

/// The choice Claude Code keeps for itself, first of its catalog.
pub(super) const DEFAULT_MODEL: &str = "default";

fn catalog_model(model: &Value) -> Option<ModelInfo> {
    let text = |key: &str| model[key].as_str().map(str::to_owned);
    let levels = model["supportedEffortLevels"].as_array();
    Some(ModelInfo {
        id: text("value")?,
        name: text("displayName")?,
        description: text("description").unwrap_or_default(),
        efforts: levels
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .filter_map(|level| level.as_str().map(str::to_owned))
            .collect(),
        default_effort: None,
        fast: (model["supportsFastMode"] == true).then(|| FastTier {
            id: FAST_MODE.into(),
            description: "Requires usage credits".into(),
        }),
        modes: if model["supportsAutoMode"] == true {
            vec![
                PermissionMode::Plan,
                PermissionMode::Ask,
                PermissionMode::Auto,
                PermissionMode::Full,
            ]
        } else {
            vec![
                PermissionMode::Plan,
                PermissionMode::Ask,
                PermissionMode::Full,
            ]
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
    if config.mode == Mode::Termorcharness {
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
        assert!(catalog_model(&json!({ "displayName": "sans valeur" })).is_none());
    }
}
