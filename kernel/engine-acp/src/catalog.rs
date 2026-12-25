//! The models an agent offers, as its session declares them: a config option of category
//! `model` (`session/set_config_option`), or the older `models` state (`session/set_model`).
//! Nothing is sent to a model. An agent that declares none runs on its own choice.
use crate::rpc::{self, AgentProcess, RpcError};
use crate::{check, AcpConfig, PROTOCOL_VERSION};
use orcharness_kernel_core::engine::{EngineError, ModelInfo};
use orcharness_kernel_core::permissions::PermissionMode;
use serde_json::{json, Value};
use std::time::Duration;

/// The model of an agent that names none: its own choice.
pub const DEFAULT_MODEL: &str = "default";

/// How a session changes its model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelSlot {
    /// `session/set_config_option` with this `configId`.
    Option(String),
    /// `session/set_model` (the protocol's older, unstable method).
    Model,
    /// The session advertised no way to change models.
    None,
}

impl ModelSlot {
    fn method(&self) -> &str {
        match self {
            Self::Option(_) => "session/set_config_option",
            Self::Model => "session/set_model",
            Self::None => unreachable!("a model slot is required for a model request"),
        }
    }

    fn current<'a>(&self, answer: &'a Value) -> Option<&'a str> {
        match self {
            Self::Option(config) => answer["configOptions"]
                .as_array()?
                .iter()
                .find(|option| option["id"] == *config)?["currentValue"]
                .as_str(),
            Self::Model => answer["models"]["currentModelId"].as_str(),
            Self::None => None,
        }
    }
}

/// A session's observed model and its own starting choice. Both ACP drivers use the
/// same negotiation so that a timed-out set cannot override a later prompt's model.
pub(crate) struct SessionModel {
    slot: ModelSlot,
    default: Option<String>,
    active: Option<String>,
    selection_requested: bool,
    pending: Option<(Value, String)>,
}

pub(crate) struct ModelError {
    pub error: EngineError,
    pub refused: bool,
}

impl SessionModel {
    pub fn new(answer: &Value, loaded: bool) -> Self {
        let (slot, _) = session_models(answer);
        let active = slot.current(answer).map(str::to_owned);
        Self {
            slot,
            default: if loaded { None } else { active.clone() },
            active,
            selection_requested: false,
            pending: None,
        }
    }

    pub fn active(&self) -> Option<&str> {
        self.active.as_deref()
    }

    fn acknowledge(&mut self, answer: &Value, requested: &str) {
        self.active = self
            .slot
            .current(answer)
            // A successful legacy set_model has no required model in the response.
            .or((self.slot == ModelSlot::Model).then_some(requested))
            .map(str::to_owned);
    }

    pub fn apply(
        &mut self,
        process: &mut AgentProcess,
        session_id: &str,
        requested: Option<&str>,
        agent: &str,
        timeout: Duration,
    ) -> Result<(), ModelError> {
        if let Some((id, model)) = self.pending.take() {
            match process.settle_request(self.slot.method(), id, timeout) {
                Ok(answer) => self.acknowledge(&answer, &model),
                // This was an earlier turn's choice, so its refusal cannot fail this one.
                Err(RpcError::Remote { .. }) => {}
                Err(error) => return Err(self.transport_error(error, &model)),
            }
        }
        let Some(model) = requested.or(self.default.as_deref()) else {
            if self.selection_requested {
                return Err(ModelError {
                    error: EngineError(format!(
                        "{agent} did not report this session's default model"
                    )),
                    refused: true,
                });
            }
            return Ok(());
        };
        let model = model.to_owned();
        if self.active() == Some(&model) {
            return Ok(());
        }
        let params = match &self.slot {
            ModelSlot::Option(config) => {
                json!({ "sessionId": session_id, "configId": config, "value": model })
            }
            ModelSlot::Model => json!({ "sessionId": session_id, "modelId": model }),
            ModelSlot::None => {
                return Err(ModelError {
                    error: EngineError(format!("{agent} offers no model choice")),
                    refused: true,
                })
            }
        };
        self.selection_requested = true;
        match process.request(self.slot.method(), params, timeout) {
            Ok(answer) => {
                self.acknowledge(&answer, &model);
                if requested.is_none() && self.active() != Some(&model) {
                    return Err(ModelError {
                        error: EngineError(format!(
                            "{agent} did not confirm the default model {model}"
                        )),
                        refused: true,
                    });
                }
                Ok(())
            }
            Err(error @ RpcError::Remote { .. }) => Err(ModelError {
                error: EngineError(error.to_string()),
                refused: true,
            }),
            Err(error) => Err(self.transport_error(error, &model)),
        }
    }

    fn transport_error(&mut self, error: RpcError, model: &str) -> ModelError {
        if let RpcError::Timeout { id, .. } = &error {
            self.pending = Some((id.clone(), model.to_owned()));
        }
        ModelError {
            error: EngineError(error.to_string()),
            refused: false,
        }
    }
}

/// The model choice a `session/new` answer declares, and its models: id, name, description.
pub fn session_models(answer: &Value) -> (ModelSlot, Vec<(String, String, String)>) {
    let text = |value: &Value, key: &str| value[key].as_str().unwrap_or_default().to_owned();
    let options = answer["configOptions"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    if let Some(option) = options
        .iter()
        .find(|o| o["category"] == "model" && o["type"] == "select")
    {
        // Options are flat, or grouped under `options` of each group.
        let mut models = Vec::new();
        for entry in option["options"].as_array().into_iter().flatten() {
            let inner = entry["options"].as_array();
            for value in inner.map_or(std::slice::from_ref(entry), Vec::as_slice) {
                if let Some(id) = value["value"].as_str() {
                    models.push((
                        id.to_owned(),
                        text(value, "name"),
                        text(value, "description"),
                    ));
                }
            }
        }
        return (ModelSlot::Option(text(option, "id")), models);
    }
    let available = answer["models"]["availableModels"].as_array();
    match available {
        Some(list) => (
            ModelSlot::Model,
            list.iter()
                .filter_map(|m| {
                    let id = m["modelId"].as_str()?.to_owned();
                    Some((id, text(m, "name"), text(m, "description")))
                })
                .collect(),
        ),
        None => (ModelSlot::None, Vec::new()),
    }
}

/// Every mode is orcharness's: the kernel and the cards hold them, whatever the agent knows.
fn info(id: String, name: String, description: String) -> ModelInfo {
    ModelInfo {
        resolved_id: None,
        release_date: None,
        context_options: Default::default(),
        context_window: None,
        name: if name.is_empty() { id.clone() } else { name },
        id,
        description,
        efforts: Vec::new(),
        default_effort: None,
        fast: None,
        modes: vec![
            PermissionMode::Plan,
            PermissionMode::Auto,
            PermissionMode::Full,
        ],
    }
}

/// The catalog of `answer`; the agent's own choice when it declares none.
pub fn catalog(agent_name: &str, answer: &Value) -> Vec<ModelInfo> {
    let (_, models) = session_models(answer);
    if models.is_empty() {
        let description = format!("The model {agent_name} picks itself");
        return vec![info(DEFAULT_MODEL.into(), agent_name.into(), description)];
    }
    models
        .into_iter()
        .map(|(id, name, description)| info(id, name, description))
        .collect()
}

/// `initialize` and its check, the same at every start.
pub(crate) fn initialize(process: &mut AgentProcess, config: &AcpConfig) -> Result<Value, String> {
    let answer = process
        .request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "clientCapabilities": check::client_capabilities(config.agent.found.is_some()),
                "clientInfo": { "name": "orcharness", "title": "orcharness", "version": orcharness_kernel_core::VERSION },
            }),
            config.request_timeout,
        )
        .map_err(|e| e.to_string())?;
    check::check_initialize(config.agent, &config.accepted_versions, &answer)?;
    Ok(answer)
}

/// The models the agent offers: it is started and opens a session in an empty folder,
/// without orcharness's MCP server nor the engine sandbox, as Claude Code's catalog is read.
pub fn models(config: &AcpConfig) -> Result<Vec<ModelInfo>, String> {
    orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
    let mut config = config.clone();
    // One no contract test validated never runs outside it (`AcpConfig::command`).
    if config.agent.found.is_none() {
        config.sandbox = None;
    }
    let cwd = config.work_dir.join("catalog");
    std::fs::create_dir_all(&cwd).map_err(|e| e.to_string())?;
    let (sender, receiver) = rpc::channel();
    let command = config.command().map_err(|e| e.to_string())?;
    let mut process = {
        let _one_at_a_time = crate::starting();
        let mut process =
            AgentProcess::spawn(command, sender, receiver).map_err(|e| e.to_string())?;
        initialize(&mut process, &config)?;
        process
    };
    let answer = process
        .request(
            "session/new",
            json!({ "cwd": cwd, "mcpServers": [] }),
            config.request_timeout,
        )
        .map_err(|e| e.to_string())?;
    Ok(catalog(config.agent.name, &answer))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_models_come_from_the_model_option_flat_or_grouped() {
        let answer = json!({ "sessionId": "s", "configOptions": [
            { "id": "mode", "name": "Mode", "category": "mode", "type": "select", "currentValue": "a", "options": [] },
            { "id": "model", "name": "Model", "category": "model", "type": "select", "currentValue": "m1", "options": [
                { "value": "m1", "name": "Model one", "description": "d" },
                { "group": "g", "name": "Group", "options": [{ "value": "m2", "name": "Model two" }] },
            ] },
        ] });
        let (slot, models) = session_models(&answer);
        assert_eq!(slot, ModelSlot::Option("model".into()));
        let ids: Vec<&str> = models.iter().map(|m| m.0.as_str()).collect();
        assert_eq!(ids, ["m1", "m2"]);
        let infos = catalog("Agent", &answer);
        assert_eq!(infos[0].name, "Model one");
        assert_eq!(
            infos[1].modes,
            [
                PermissionMode::Plan,
                PermissionMode::Auto,
                PermissionMode::Full
            ]
        );
    }

    #[test]
    fn the_older_models_state_and_an_agent_without_choice() {
        let answer = json!({ "models": { "currentModelId": "a", "availableModels": [
            { "modelId": "a", "name": "A" }, { "name": "no id" },
        ] } });
        let (slot, models) = session_models(&answer);
        assert_eq!((slot, models.len()), (ModelSlot::Model, 1));
        let own = catalog("Agent", &json!({ "sessionId": "s" }));
        assert_eq!(own.len(), 1);
        assert_eq!(
            (own[0].id.as_str(), own[0].name.as_str()),
            ("default", "Agent")
        );
    }
}
