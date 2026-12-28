//! The experimental modules as a window reads and writes them: the flags that turn
//! them on, the secret broker's identities, a declarative provider instance and the
//! publication of a task. Each is a settings
//! file of the machine's data directory, validated whole by its module before it is
//! written; what is sent here is that file's own shape.
use serde::{Deserialize, Serialize};

/// A settings file of the machine's data directory, as read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, ts(rename = "ModuleFileState"))]
pub enum FileState {
    /// No file: the module applies nothing.
    Absent,
    /// The file reads: the module applies it.
    Ready,
    /// The file does not read: nothing of it applies, `reason` says why.
    Refused,
}

/// A flag of the machine (`harness_flags`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FlagView {
    /// The flag's name (`runtime.verify`…).
    pub name: String,
    /// In French, what turning it on does.
    pub summary: String,
    /// Its maturity: `stable`, `beta` or `experimental`.
    #[cfg_attr(test, ts(type = r#""experimental" | "beta""#))]
    pub stage: String,
    /// As the running harness applies it, read when it opened.
    pub on: bool,
    /// Where that value comes from.
    #[cfg_attr(test, ts(type = r#""default" | "file" | "env" | "cli" | "session""#))]
    pub source: String,
    /// What the harness will apply once restarted, when the file was changed since.
    pub next: bool,
    /// Whether the window may turn the flag on or off (`harness_flag_set`).
    pub settable: bool,
}

/// `harness_flag_set`: `on` absent or `null` puts the flag back to its default.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FlagSet {
    /// The flag to set.
    pub name: String,
    /// The new value; `None` puts the default back.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub on: Option<bool>,
}

/// One identity of the secret broker as `secret-identities.json` writes it: never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretIdentityEntry {
    /// The name the model's code uses to ask for it.
    pub name: String,
    /// Exact host names, `:port` when not 443.
    pub hosts: Vec<String>,
    /// `Name: text{secret}text`.
    pub header: String,
}

/// One identity, and whether its value is in the vault.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SecretIdentityView {
    /// The identity as the file writes it.
    pub entry: SecretIdentityEntry,
    /// Whether the machine's vault holds its value; never the value.
    pub stored: bool,
    /// Why the vault could not say.
    pub vault_error: Option<String>,
}

/// The identities and whether each has its value (`harness_secret_identities`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SecretIdentities {
    /// The settings file, as a path.
    pub file: String,
    /// Whether it reads.
    pub state: FileState,
    /// Why it does not, when `state` is `refused`.
    pub reason: Option<String>,
    /// Its identities, in file order.
    pub identities: Vec<SecretIdentityView>,
    /// Where values are kept on this machine.
    #[cfg_attr(test, ts(type = r#""keychain" | "file""#))]
    pub vault: String,
}

/// `harness_secret_identities_save`: every identity, replacing the file.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretIdentitiesSave {
    /// The new content of the file.
    pub identities: Vec<SecretIdentityEntry>,
}

/// `harness_secret_value_set`: the value goes to the machine's vault and nowhere else.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretValueSet {
    /// The identity whose value it is.
    pub name: String,
    /// The secret value; never logged nor echoed.
    pub value: String,
}

// Never printed: the value would be in it.
impl std::fmt::Debug for SecretValueSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretValueSet")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// A model a declarative instance declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointModel {
    /// The model identifier sent to the endpoint.
    pub id: String,
    /// Display name; the identifier when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    /// Context window in tokens, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub context_tokens: Option<u64>,
    /// Most output tokens per answer, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub max_output_tokens: Option<u64>,
    /// Whether the model reads images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub images: Option<bool>,
}

/// `harness_provider_endpoint_add`: an instance of the OpenAI-compatible driver. HTTPS
/// only; `models` absent or `null` asks the endpoint for its list at each use.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct EndpointAdd {
    /// Its name on screen.
    pub label: String,
    /// The endpoint's base URL, `https://` only.
    pub base_url: String,
    /// The models it serves; `None` asks the endpoint at each use.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub models: Option<Vec<EndpointModel>>,
    /// Its API key, kept in the vault.
    pub api_key: String,
}

// Never printed: the key would be in it.
impl std::fmt::Debug for EndpointAdd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndpointAdd")
            .field("label", &self.label)
            .field("baseUrl", &self.base_url)
            .finish_non_exhaustive()
    }
}

/// `harness_publish_changes`: what is absent is chosen by the harness (branch from the
/// task id, message from the session).
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PublishCall {
    /// The task to publish.
    pub task_id: String,
    /// The branch to push to; from the task id when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub branch: Option<String>,
    /// The commit message; from the session when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub message: Option<String>,
    /// The title of the draft pull request; from the message when absent.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub title: Option<String>,
    /// The human read the diff of a tainted task and publishes it all the same.
    #[serde(default)]
    pub allow_tainted: bool,
    /// The folder the user confirmed. Required in a session with rights by folder, where
    /// only `primary` is published; the answer then names it too.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub root_id: Option<String>,
}

/// `harness_rebase_task`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RebaseCall {
    /// The task to rebase on its repository's current head.
    pub task_id: String,
    /// Lay a conflict out in the task's folder (markers) instead of changing nothing.
    #[serde(default)]
    pub with_conflicts: bool,
}
