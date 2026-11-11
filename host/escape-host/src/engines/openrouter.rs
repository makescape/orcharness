//! OpenRouter uses its official HTTPS API directly, without a local agent program.
use super::{Connection, Driver, EngineIdentity, Entry, InstanceSpec, TokenReport};
use crate::model_catalog::openrouter;
use escape_core::engine::{Engine, ModelInfo};
use escape_core::engine_env::SecretValue;
use std::path::Path;

mod direct;
mod response;
mod transport;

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
        key(at.identity)?.clone(),
        models,
        at.capabilities,
        at.rules.as_deref(),
        at.notes.as_deref(),
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engines::EngineChoice;
    use escape_core::engine_env::SecretEnv;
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
