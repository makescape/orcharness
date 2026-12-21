//! Provider instances as the window adds, changes and reads them: how one signs in,
//! where an instance billed to the API sends its requests, whether sessions may start.
use serde::{Deserialize, Serialize};

/// How an instance signs in. Only what its driver declares is accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "kebab-case")]
pub enum AuthMethod {
    /// The provider's subscription, signed in by the engine's own CLI in the home.
    Subscription,
    /// An API key, held by the machine's vault (step 5 of the migration).
    ApiKey,
    /// The providers of an ACP agent, connected in its own terminal (OpenCode).
    AgentProviders,
}

/// Where an instance billed to the API sends its requests: an address of orcharness's,
/// never one a user or `providers.json` gives (`ApiEndpoint`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(test, ts(rename = "ApiEndpointId"))]
pub enum Endpoint {
    /// Anthropic's Messages API.
    Anthropic,
    /// OpenAI's API.
    Openai,
    /// OpenRouter's API.
    Openrouter,
}

/// Whether sessions may start on an instance, and if not why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", tag = "state", content = "reason")]
#[cfg_attr(test, ts(rename = "InstanceAvailability"))]
pub enum Availability {
    /// Sessions may start.
    Ready,
    /// Turned off by the user.
    Disabled,
    /// Listed with its reason, never replaced by another identity.
    Unavailable(String),
}

/// An endpoint a driver reaches with an API key: its id, its name on screen, the
/// variable its key is kept under, and the one its engine reads it from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct ApiEndpoint {
    /// Which endpoint.
    #[serde(rename = "id")]
    pub endpoint: Endpoint,
    /// Its name on screen.
    pub name: &'static str,
    /// The vault variable its key is kept under.
    pub variable: &'static str,
    /// The engine's own variable for that key (Claude Code reads OpenRouter's key as
    /// `ANTHROPIC_AUTH_TOKEN`); not shown.
    #[serde(skip)]
    pub engine_variable: &'static str,
}

/// `harness_provider_instance_add`.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InstanceAdd {
    /// The driver the instance runs (`claude`, `codex`, an ACP agent…).
    pub driver: String,
    /// Its name on screen.
    pub label: String,
    /// How it signs in.
    pub auth: AuthMethod,
    /// For an API key: where it sends requests, its driver's direct API when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub endpoint: Option<Endpoint>,
    /// The key, for an API key instance; stored in the vault, never echoed.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub api_key: Option<String>,
}

/// `harness_provider_instance_update`: what is absent stays as it is.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct InstanceUpdate {
    /// The instance to change.
    pub instance: String,
    /// A new name on screen.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub label: Option<String>,
    /// Turns the instance on or off.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub enabled: Option<bool>,
    /// A new key, for an API key instance.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub api_key: Option<String>,
}

// Never printed: the key would be in it.
impl std::fmt::Debug for InstanceAdd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceAdd")
            .field("driver", &self.driver)
            .field("auth", &self.auth)
            .field("endpoint", &self.endpoint)
            .field("apiKey", &self.api_key.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for InstanceUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstanceUpdate")
            .field("instance", &self.instance)
            .field("apiKey", &self.api_key.as_ref().map(|_| "…"))
            .finish_non_exhaustive()
    }
}
