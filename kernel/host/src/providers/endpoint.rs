//! Where an instance billed to the API sends its requests. Each driver declares the
//! endpoints it reaches (`InstanceSpec::endpoints`), the first one its direct API; the
//! addresses are orcharness's constants (`orcharness_kernel_engine_claude::OPENROUTER_BASE_URL`,
//! `orcharness_kernel_engine_codex::OPENROUTER_BASE_URL`), never given by a user or by
//! `providers.json`: an entry naming one of its own is unavailable.
use super::model::{AuthMethod, Endpoint, Instance};
use crate::engines::EngineChoice;

pub use orcharness_rpc::providers::ApiEndpoint;

/// Anthropic's direct API endpoint for Claude requests.
pub const ANTHROPIC: ApiEndpoint = ApiEndpoint {
    endpoint: Endpoint::Anthropic,
    name: "Anthropic",
    variable: "ANTHROPIC_API_KEY",
    engine_variable: "ANTHROPIC_API_KEY",
};
/// OpenAI's direct API endpoint for Codex requests.
pub const OPENAI: ApiEndpoint = ApiEndpoint {
    endpoint: Endpoint::Openai,
    name: "OpenAI",
    variable: "OPENAI_API_KEY",
    engine_variable: "OPENAI_API_KEY",
};
/// OpenRouter's OpenAI-compatible API endpoint.
pub const OPENROUTER: ApiEndpoint = ApiEndpoint {
    endpoint: Endpoint::Openrouter,
    name: "OpenRouter",
    variable: "OPENROUTER_API_KEY",
    engine_variable: "OPENROUTER_API_KEY",
};
/// OpenRouter for Claude Code: its Anthropic-compatible gateway, the key as a token.
pub const OPENROUTER_FOR_CLAUDE: ApiEndpoint = ApiEndpoint {
    endpoint: Endpoint::Openrouter,
    name: "OpenRouter",
    variable: "OPENROUTER_API_KEY",
    engine_variable: orcharness_kernel_engine_claude::AUTH_TOKEN_ENV,
};
/// OpenRouter for Codex: a model provider of its `config.toml`, the key by `env_key`.
pub const OPENROUTER_FOR_CODEX: ApiEndpoint = ApiEndpoint {
    endpoint: Endpoint::Openrouter,
    name: "OpenRouter",
    variable: "OPENROUTER_API_KEY",
    engine_variable: orcharness_kernel_engine_codex::OPENROUTER_KEY_ENV,
};

/// The endpoint of `instance`: `None` for one that is not billed to the API. An
/// instance billed to the API without one (created before endpoints) uses its driver's
/// direct API. Refused: an endpoint its driver does not reach, an address of its own,
/// a key kept under another variable than its endpoint's.
pub(super) fn of(
    engine: EngineChoice,
    instance: &Instance,
) -> Result<Option<&'static ApiEndpoint>, String> {
    // The declarative driver sends to the instance's own HTTPS address, checked by
    // `super::declarative::check`, never to one of these endpoints.
    if super::declarative::is(engine) {
        return match instance.endpoint {
            None => Ok(None),
            Some(_) => Err(
                "declarative instance: no orcharness endpoint (endpoint), its address is baseUrl"
                    .into(),
            ),
        };
    }
    if instance.base_url.is_some() {
        return Err("API address refused: orcharness only sends to the addresses it knows".into());
    }
    if instance.auth != AuthMethod::ApiKey {
        return match instance.endpoint {
            None => Ok(None),
            Some(_) => Err("only an \"API key\" instance has an endpoint".into()),
        };
    }
    let endpoints = engine.instances().endpoints;
    let api = match instance.endpoint {
        None => endpoints.first(),
        Some(wanted) => endpoints.iter().find(|api| api.endpoint == wanted),
    }
    .ok_or_else(|| format!("{} does not reach this endpoint", engine.name()))?;
    let keys: Vec<&str> = instance
        .environment
        .iter()
        .filter(|var| var.secret.is_some())
        .map(|var| var.name.as_str())
        .collect();
    if keys != [api.variable] {
        return Err(format!(
            "the key of a {} instance is kept under {}",
            api.name, api.variable
        ));
    }
    Ok(Some(api))
}

/// The endpoint of `engine` named `wanted`, its direct API when none is named.
pub(super) fn find(
    engine: EngineChoice,
    wanted: Option<Endpoint>,
) -> Result<&'static ApiEndpoint, String> {
    let endpoints = engine.instances().endpoints;
    match wanted {
        None => endpoints.first(),
        Some(wanted) => endpoints.iter().find(|api| api.endpoint == wanted),
    }
    .ok_or_else(|| format!("{} does not reach this endpoint", engine.name()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{EnvVar, Home};

    fn instance(endpoint: Option<Endpoint>, var: &str) -> Instance {
        Instance {
            driver: "claude".into(),
            label: None,
            home: Home::Managed("instances/claude-x".into()),
            auth: AuthMethod::ApiKey,
            environment: vec![EnvVar {
                name: var.into(),
                value: None,
                secret: Some("provider-env-claude-x-key".into()),
            }],
            enabled: true,
            created_at_ms: None,
            legacy_account: None,
            endpoint,
            base_url: None,
            protocol: None,
            models: None,
        }
    }

    #[test]
    fn an_endpoint_is_one_its_driver_reaches_with_its_own_variable() {
        let claude = EngineChoice::parse("claude").unwrap();
        let codex = EngineChoice::parse("codex").unwrap();
        // Before endpoints: the direct API.
        let api = of(claude, &instance(None, "ANTHROPIC_API_KEY"))
            .unwrap()
            .unwrap();
        assert_eq!(api.endpoint, Endpoint::Anthropic);
        let api = of(
            claude,
            &instance(Some(Endpoint::Openrouter), "OPENROUTER_API_KEY"),
        )
        .unwrap()
        .unwrap();
        assert_eq!(api.engine_variable, "ANTHROPIC_AUTH_TOKEN");
        // Not Claude's, not its variable.
        assert!(of(claude, &instance(Some(Endpoint::Openai), "OPENAI_API_KEY")).is_err());
        assert!(of(
            claude,
            &instance(Some(Endpoint::Openrouter), "ANTHROPIC_API_KEY")
        )
        .is_err());
        let mut codex_key = instance(Some(Endpoint::Openrouter), "OPENROUTER_API_KEY");
        codex_key.driver = "codex".into();
        assert_eq!(
            of(codex, &codex_key).unwrap().unwrap().engine_variable,
            "OPENROUTER_API_KEY"
        );
        // An address of the file's own: refused, whatever it says.
        let mut elsewhere = instance(Some(Endpoint::Openrouter), "OPENROUTER_API_KEY");
        elsewhere.base_url = Some(serde_json::json!("https://openrouter.ai.attacker.example"));
        assert!(of(claude, &elsewhere).unwrap_err().contains("address"));
        // An endpoint orcharness does not know does not even read.
        let unknown = serde_json::json!({
            "driver": "claude", "home": { "managed": "instances/x" }, "auth": "api-key",
            "endpoint": "azure"
        });
        assert!(serde_json::from_value::<Instance>(unknown).is_err());
    }

    #[test]
    fn the_window_reads_each_endpoint_by_id_name_and_variable() {
        assert_eq!(
            serde_json::to_value(OPENROUTER_FOR_CLAUDE).unwrap(),
            serde_json::json!({ "id": "openrouter", "name": "OpenRouter", "variable": "OPENROUTER_API_KEY" })
        );
    }
}
