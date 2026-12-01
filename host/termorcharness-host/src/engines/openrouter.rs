//! OpenRouter uses its official HTTPS API directly, without a local agent program.
//! The same driver, on another HTTPS address, is the OpenAI-compatible driver of the
//! declarative provider instances (`providers::declarative`, flag
//! `providers.declarative`): [`compatible_entry`], [`compatible`].
use super::{Connection, Driver, EngineIdentity, Entry, InstanceSpec, TokenReport};
use crate::model_catalog::openrouter;
use std::path::Path;
use termorcharness_core::engine::Capabilities;
use termorcharness_core::engine::{Engine, ModelInfo};
use termorcharness_core::engine_env::SecretValue;

mod direct;
mod response;
mod transport;

pub(crate) use transport::Target;

pub(super) fn entry() -> Entry {
    Entry {
        id: "openrouter",
        name: "OpenRouter",
        logo: "openrouter",
        provider: "openrouter",
        provider_name: "OpenRouter",
        accounts: None,
        instances: InstanceSpec {
            home: "openrouter-home",
            borrowed_login: false,
            borrowed_refusal: |_| None,
            auth: &[crate::providers::AuthMethod::ApiKey],
            env: &["OPENROUTER_API_KEY"],
            endpoints: &[crate::providers::endpoint::OPENROUTER],
        },
        mode_names: &[],
        usage: TokenReport::PerTurn {
            kind: "engine.openrouter.usage",
            tokens: "/usage/totalTokens",
        },
        native: false,
        trial: false,
        gate: None,
        driver: Driver::Api { connect, models },
        program: None,
    }
}

fn key(identity: &EngineIdentity) -> Result<&SecretValue, String> {
    if identity.home.is_none()
        || identity.endpoint != Some(crate::providers::Endpoint::Openrouter)
        || identity.secret_env.names() != ["OPENROUTER_API_KEY"]
    {
        return Err(
            "OpenRouter demande une connexion avec sa propre clé d’API dans Fournisseurs".into(),
        );
    }
    identity
        .secret_env
        .values()
        .next()
        .ok_or_else(|| "clé OpenRouter absente".into())
}

fn catalog(identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<openrouter::Model>, String> {
    key(identity)?;
    openrouter::models(&crate::providers::openrouter::document(data_dir))
}

fn models(identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    Ok(catalog(identity, data_dir)?
        .iter()
        .map(openrouter::Model::info)
        .collect())
}

fn connect(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let models = catalog(at.identity, at.data_dir)?;
    Ok(Box::new(direct::Direct::new(
        direct::Service::openrouter(),
        key(at.identity)?.clone(),
        models,
        at.capabilities,
        at.rules.as_deref(),
        at.notes.as_deref(),
    )?))
}

/// The registry entry of the OpenAI-compatible driver. Out of `ENGINES`: parsed by id,
/// listed and offered only while `providers.declarative` is on (`providers::declarative`).
pub(super) fn compatible_entry() -> Entry {
    use crate::providers::declarative;
    Entry {
        id: declarative::DRIVER,
        name: "Compatible OpenAI",
        logo: declarative::DRIVER,
        provider: declarative::DRIVER,
        provider_name: "Point d’accès compatible OpenAI",
        accounts: None,
        instances: InstanceSpec {
            home: "openai-compatible-home",
            borrowed_login: false,
            borrowed_refusal: |_| None,
            auth: &[crate::providers::AuthMethod::ApiKey],
            env: &[declarative::KEY_VAR],
            // Its address is the instance's own `baseUrl`, never one of termorcharness's endpoints.
            endpoints: &[],
        },
        mode_names: &[],
        usage: TokenReport::PerTurn {
            kind: "engine.openai-compatible.usage",
            tokens: "/usage/totalTokens",
        },
        native: false,
        trial: false,
        gate: None,
        driver: Driver::Api {
            connect: declarative::connect,
            models: declarative::models,
        },
        program: None,
    }
}

/// The direct chat-completions engine on `target`, for a declarative instance: models
/// are named by their own ids, its events are `openai-compatible.*`.
pub(crate) fn compatible(
    target: Target,
    key: SecretValue,
    models: Vec<openrouter::Model>,
    capabilities: Capabilities,
    rules: Option<&str>,
    notes: Option<&str>,
) -> Result<Box<dyn Engine>, String> {
    let service = direct::Service {
        target,
        id: crate::providers::declarative::DRIVER,
        engine: "termorcharness-openai-compatible",
        prefix: "",
        omit_unknown_output: true,
        cache_hints: false,
    };
    Ok(Box::new(direct::Direct::new(
        service,
        key,
        models,
        capabilities,
        rules,
        notes,
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::EngineChoice;
    use termorcharness_core::engine_env::SecretEnv;
    #[test]
    fn openrouter_is_a_direct_api_without_a_shared_runtime() {
        let router = EngineChoice::parse("openrouter").unwrap();
        assert!(!router.has_accounts());
        assert_eq!(router.runtime().id(), "openrouter");
        assert!(!router.uses_runtime("opencode"));
        assert!(!EngineChoice::parse("opencode")
            .unwrap()
            .uses_runtime("openrouter"));
        assert!(!router.uses_runtime("claude"));
        assert!(key(&EngineIdentity::default()).is_err());
        let identity = EngineIdentity {
            home: Some("instances/openrouter-test".into()),
            endpoint: Some(crate::providers::Endpoint::Openrouter),
            secret_env: SecretEnv::new(vec![(
                "OPENROUTER_API_KEY".into(),
                SecretValue::new("test".into()),
            )]),
            ..Default::default()
        };
        assert_eq!(key(&identity).unwrap().expose(), "test");
        // Listing models is local even for a key that has never contacted the API.
        let dir = tempfile::tempdir().unwrap();
        let listed = models(&identity, dir.path()).unwrap();
        assert!(!listed.is_empty());
        assert!(listed
            .iter()
            .all(|model| model.id.starts_with("openrouter/")));
        assert!(router.program(dir.path()).is_none());
        assert!(!router.has_managed_program());
    }
}
