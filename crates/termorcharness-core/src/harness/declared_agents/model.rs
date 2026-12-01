//! The model of a declared agent: as written, then resolved against the engine's own
//! catalog (`harness_models`, the same the model picker shows), never a list of termorcharness's.
//!
//! - absent or `inherit`: the task's engine, on the model and effort of its session
//!   (the engine's defaults while the host named none);
//! - `strong` (`fort`), `fast` (`rapide`): a role, on the task's engine or on the one
//!   named before it (`codex:strong`). The catalog lists the engine's models in its own
//!   order, its recommended one first, and says nothing of speed: `strong` is that first
//!   model at its highest effort, `fast` the same model at its lowest. Asking for another,
//!   smaller model is `engine:model`;
//! - `engine:model`: an engine of the registry and one of its models; `engine:default`,
//!   that engine's default model, as a bare `delegate` to it runs.
//!
//! An engine the machine does not have leaves the agent out. A model the catalog does not
//! list, or a catalog that cannot be read, is a warning when the agents are loaded, never
//! a failure of `delegate`: the agent then runs on its engine's default model (or, when
//! the catalog could not be read, on the model as written, unchecked).
use super::super::agents::AgentSource;
use super::file::Format;
use crate::engine::ModelInfo;
use serde::Serialize;
use std::collections::HashMap;

/// The registry's id for Claude Code, whose format `.claude/agents` is: an unqualified
/// model there is one of its own.
pub(super) const CLAUDE_CODE_ENGINE: &str = "claude";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Strong,
    Fast,
}

impl Role {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "strong" | "fort" => Some(Self::Strong),
            "fast" | "rapide" => Some(Self::Fast),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ModelSpec {
    /// The task's engine, its default model.
    Inherit,
    /// `engine:default`: another engine, its default model.
    Default {
        engine: String,
    },
    /// `None`: the task's engine.
    Role {
        engine: Option<String>,
        role: Role,
    },
    Model {
        engine: String,
        model: String,
    },
}

impl ModelSpec {
    /// `model:` of an agent file; why not, for the user.
    pub(super) fn parse(text: &str, format: Format) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() || text == "inherit" {
            return Ok(Self::Inherit);
        }
        if let Some(role) = Role::parse(text) {
            return Ok(Self::Role { engine: None, role });
        }
        if let Some((engine, model)) = text.split_once(':') {
            let (engine, model) = (engine.trim(), model.trim());
            if engine.is_empty() || model.is_empty() || model == "inherit" {
                return Err(format!(
                    "modèle « {text} » illisible : moteur:modèle, strong ou fast"
                ));
            }
            if model == "default" {
                return Ok(Self::Default {
                    engine: engine.to_owned(),
                });
            }
            return Ok(match Role::parse(model) {
                Some(role) => Self::Role {
                    engine: Some(engine.to_owned()),
                    role,
                },
                None => Self::Model {
                    engine: engine.to_owned(),
                    model: model.to_owned(),
                },
            });
        }
        match format {
            Format::ClaudeCode => Ok(Self::Model {
                engine: CLAUDE_CODE_ENGINE.to_owned(),
                model: text.to_owned(),
            }),
            Format::Termorcharness => Err(format!(
                "modèle « {text} » sans moteur : écrire moteur:modèle, strong ou fast ; l'agent prend le modèle par défaut"
            )),
        }
    }

    pub(super) fn engine(&self) -> Option<&str> {
        match self {
            Self::Inherit | Self::Role { engine: None, .. } => None,
            Self::Role {
                engine: Some(engine),
                ..
            }
            | Self::Default { engine }
            | Self::Model { engine, .. } => Some(engine),
        }
    }
}

/// What a sub-agent runs on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Resolved {
    pub engine: String,
    /// `None`: the engine's default.
    pub model: Option<String>,
    pub effort: Option<String>,
    /// No `model:` or `inherit`: on the session's own engine the agent takes the
    /// session's model and effort when it starts ([`crate::harness::Task`]). An
    /// `engine:default`, or a model the catalog did not have, stays the engine's default.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inherit: bool,
}

/// The catalogs read while resolving the agents of one load, by engine.
#[derive(Default)]
pub(super) struct Catalogs(HashMap<String, Result<Vec<ModelInfo>, String>>);

impl Catalogs {
    fn get(&mut self, source: &dyn AgentSource, engine: &str) -> &Result<Vec<ModelInfo>, String> {
        self.0
            .entry(engine.to_owned())
            .or_insert_with(|| source.models(engine))
    }
}

/// `spec` resolved with `source`'s engines and catalogs: what it runs on, with a warning
/// when it is not quite what was asked; `Err` when its engine is not there.
pub(super) fn resolve(
    spec: &ModelSpec,
    source: &dyn AgentSource,
    catalogs: &mut Catalogs,
) -> Result<(Resolved, Option<String>), String> {
    let engines = source.engines();
    let engine = spec.engine().unwrap_or(source.home_engine()).to_owned();
    if !engines.is_empty() && !engines.contains(&engine) {
        return Err(format!(
            "moteur « {engine} » absent de cette machine ({}) : agent non chargé",
            engines.join(", ")
        ));
    }
    let mut resolved = Resolved {
        engine: engine.clone(),
        inherit: matches!(spec, ModelSpec::Inherit),
        ..Resolved::default()
    };
    let warning = match spec {
        ModelSpec::Inherit | ModelSpec::Default { .. } => None,
        ModelSpec::Role { role, .. } => match catalogs.get(source, &engine) {
            Ok(models) => match models.first() {
                Some(first) => {
                    resolved.model = Some(first.id.clone());
                    resolved.effort = match role {
                        Role::Strong => first.efforts.last().cloned(),
                        Role::Fast => first.efforts.first().cloned(),
                    };
                    None
                }
                None => Some(format!(
                    "catalogue de {engine} vide : modèle par défaut du moteur"
                )),
            },
            Err(e) => Some(format!(
                "catalogue de {engine} illisible ({e}) : modèle par défaut du moteur"
            )),
        },
        ModelSpec::Model { model, .. } => match catalogs.get(source, &engine) {
            Ok(models) if models.iter().any(|m| m.id == *model) => {
                resolved.model = Some(model.clone());
                None
            }
            Ok(_) => Some(format!(
                "modèle « {model} » absent du catalogue de {engine} : modèle par défaut du moteur"
            )),
            Err(e) => {
                resolved.model = Some(model.clone());
                Some(format!(
                    "catalogue de {engine} illisible ({e}) : modèle « {model} » gardé sans vérification"
                ))
            }
        },
    };
    Ok((resolved, warning))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;
    use std::path::Path;
    use std::sync::Mutex;

    /// Two engines, one of which cannot list its models; counts the catalogs read.
    #[derive(Default)]
    struct Source(Mutex<usize>);

    impl AgentSource for Source {
        fn connect(
            &self,
            _: &str,
            _: &Path,
            _: &str,
            _: Option<&str>,
        ) -> Result<Box<dyn Engine>, String> {
            Err("unused".into())
        }
        fn home_engine(&self) -> &str {
            "claude"
        }
        fn engines(&self) -> Vec<String> {
            vec!["codex".into(), "claude".into()]
        }
        fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
            *self.0.lock().unwrap() += 1;
            let model = |id: &str, efforts: &[&str]| ModelInfo {
                id: id.into(),
                name: id.into(),
                description: String::new(),
                efforts: efforts.iter().map(|e| (*e).to_owned()).collect(),
                default_effort: None,
                fast: None,
                modes: Vec::new(),
            };
            match engine {
                "codex" => Ok(vec![
                    model("gpt-a", &["low", "medium", "high"]),
                    model("gpt-mini", &["low"]),
                ]),
                _ => Err("not signed in".into()),
            }
        }
    }

    fn run(text: &str, format: Format) -> Result<(Resolved, Option<String>), String> {
        let spec = ModelSpec::parse(text, format)?;
        resolve(&spec, &Source::default(), &mut Catalogs::default())
    }

    #[test]
    fn roles_come_from_the_catalog_of_the_engine() {
        let (strong, warning) = run("codex:strong", Format::Termorcharness).unwrap();
        assert_eq!(warning, None);
        assert_eq!(
            (
                strong.engine.as_str(),
                strong.model.as_deref(),
                strong.effort.as_deref()
            ),
            ("codex", Some("gpt-a"), Some("high"))
        );
        let (fast, _) = run("codex:rapide", Format::Termorcharness).unwrap();
        assert_eq!(fast.effort.as_deref(), Some("low"));
        assert_eq!(fast.model.as_deref(), Some("gpt-a"));
        let (exact, warning) = run("codex:gpt-mini", Format::Termorcharness).unwrap();
        assert_eq!((exact.model.as_deref(), warning), (Some("gpt-mini"), None));
        // Another engine as a bare `delegate` runs it: no catalog read.
        let (default, warning) = run("codex:default", Format::Termorcharness).unwrap();
        assert_eq!(
            (default.engine.as_str(), default.model, warning),
            ("codex", None, None)
        );
    }

    #[test]
    fn what_cannot_be_checked_is_a_warning_and_a_missing_engine_leaves_the_agent_out() {
        let (inherit, warning) = run("", Format::Termorcharness).unwrap();
        assert_eq!(
            (inherit.engine.as_str(), inherit.model, warning),
            ("claude", None, None)
        );
        // The task's engine (claude) cannot list its models: the default one.
        let (role, warning) = run("fort", Format::Termorcharness).unwrap();
        assert_eq!(role.model, None);
        assert!(warning.unwrap().contains("illisible (not signed in)"));
        // Claude Code's own files name its models without an engine.
        let (haiku, warning) = run("haiku", Format::ClaudeCode).unwrap();
        assert_eq!(
            (haiku.engine.as_str(), haiku.model.as_deref()),
            ("claude", Some("haiku"))
        );
        assert!(warning.unwrap().contains("sans vérification"));
        let (unknown, warning) = run("codex:gpt-9", Format::Termorcharness).unwrap();
        assert_eq!(unknown.model, None);
        assert!(warning.unwrap().contains("absent du catalogue"));
        assert!(run("opencode:x", Format::Termorcharness)
            .unwrap_err()
            .contains("absent de cette machine (codex, claude)"));
        assert!(ModelSpec::parse("haiku", Format::Termorcharness).is_err());
        assert!(ModelSpec::parse("codex:", Format::Termorcharness).is_err());
    }

    #[test]
    fn a_catalog_is_read_once_per_load() {
        let source = Source::default();
        let mut catalogs = Catalogs::default();
        for text in ["codex:strong", "codex:fast", "codex:gpt-a"] {
            let spec = ModelSpec::parse(text, Format::Termorcharness).unwrap();
            resolve(&spec, &source, &mut catalogs).unwrap();
        }
        assert_eq!(*source.0.lock().unwrap(), 1);
    }
}
