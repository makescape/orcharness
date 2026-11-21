//! The experimental modules as a window reads and writes them: the flags that turn
//! them on, the quota fallback policy, the schedules, the secret broker's identities,
//! a declarative provider instance and the publication of a task. Each is a settings
//! file of the machine's data directory, validated whole by its module before it is
//! written; what is sent here is that file's own shape.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// A settings file of the machine's data directory, as read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, ts(rename = "ModuleFileState"))]
pub enum FileState {
    /// No file: the module applies nothing.
    Absent,
    Ready,
    /// The file does not read: nothing of it applies, `reason` says why.
    Refused,
}

/// A flag of the machine (`harness_flags`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FlagView {
    pub name: String,
    /// In French, what turning it on does.
    pub summary: String,
    #[cfg_attr(test, ts(type = r#""experimental" | "beta""#))]
    pub stage: String,
    /// As the running harness applies it, read when it opened.
    pub on: bool,
    /// Where that value comes from.
    #[cfg_attr(test, ts(type = r#""default" | "file" | "env" | "cli" | "session""#))]
    pub source: String,
    /// What the harness will apply once restarted, when the file was changed since.
    pub next: bool,
    /// A module of the roadmap: the window may turn it on or off (`harness_flag_set`).
    pub settable: bool,
}

/// `harness_flag_set`: `on` absent or `null` puts the flag back to its default.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct FlagSet {
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub on: Option<bool>,
}

/// `engine-fallbacks.json` (`harness_quota_fallbacks`): for an instance, the ordered
/// instances it may fall back to. An empty list is an explicit refusal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct QuotaFallbacks {
    pub file: String,
    pub state: FileState,
    pub reason: Option<String>,
    pub fallbacks: BTreeMap<String, Vec<String>>,
    pub max_fallbacks: usize,
}

/// `harness_quota_fallbacks_save`: the whole policy, replacing the file.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuotaFallbacksSave {
    pub fallbacks: BTreeMap<String, Vec<String>>,
}

/// When a schedule fires: `times` (local `HH:MM`) or `everyMinutes`, on `days`
/// (`mon`..`sun`, every day when absent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub times: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub every_minutes: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub days: Option<Vec<String>>,
}

/// One schedule as `schedules.json` writes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleEntry {
    pub id: String,
    pub enabled: bool,
    pub rule: ScheduleRule,
    /// Absolute path of the project's folder on the machine.
    pub project: String,
    pub prompt: String,
    pub engine: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub instance: Option<String>,
    /// `plan`, `ask` or `auto`: never wider.
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub approval: Option<ScheduleApproval>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScheduleApproval {
    pub coordinator: String,
    pub common_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub directory_identity: Option<String>,
    pub system: Option<String>,
    pub system_digest: Option<String>,
}

/// What the host kept of a schedule's runs (`schedules-state.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ScheduleRun {
    /// When the host first saw the entry as it is: no slot before it fires.
    pub since_ms: i64,
    pub last_slot_ms: Option<i64>,
    pub last_task: Option<String>,
    /// Starts that failed in a row.
    pub failures: u32,
    /// Why the host stopped this schedule; changing its entry starts it again.
    pub disabled: Option<String>,
    /// A run still being admitted or requiring reconciliation.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub starting: Option<String>,
    /// Why admission cannot be reconciled automatically.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub start_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ScheduleView {
    pub entry: ScheduleEntry,
    /// `None` until the host has seen the entry (within a tick of 30 s), or after it changed.
    pub run: Option<ScheduleRun>,
}

/// `schedules.json` and its runs (`harness_schedules`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct Schedules {
    pub file: String,
    pub state: FileState,
    pub reason: Option<String>,
    pub schedules: Vec<ScheduleView>,
    pub max_schedules: usize,
    pub min_every_minutes: u32,
    pub max_every_minutes: u32,
    /// Failed starts in a row after which the host stops a schedule.
    pub max_failures: u32,
}

/// `harness_schedules_save`: every schedule, replacing the file.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SchedulesSave {
    pub schedules: Vec<ScheduleEntry>,
}

/// One identity of the secret broker as `secret-identities.json` writes it: never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretIdentityEntry {
    pub name: String,
    /// Exact host names, `:port` when not 443.
    pub hosts: Vec<String>,
    /// `Name: text{secret}text`.
    pub header: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SecretIdentityView {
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
    pub file: String,
    pub state: FileState,
    pub reason: Option<String>,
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
    pub identities: Vec<SecretIdentityEntry>,
}

/// `harness_secret_value_set`: the value goes to the machine's vault and nowhere else.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SecretValueSet {
    pub name: String,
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
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional = nullable))]
    pub max_output_tokens: Option<u64>,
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
    pub label: String,
    pub base_url: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub models: Option<Vec<EndpointModel>>,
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
    pub task_id: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub branch: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub message: Option<String>,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub title: Option<String>,
    /// The human read the diff of a tainted task and publishes it all the same.
    #[serde(default)]
    pub allow_tainted: bool,
}

/// `harness_rebase_task`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RebaseCall {
    pub task_id: String,
    /// Lay a conflict out in the task's folder (markers) instead of changing nothing.
    #[serde(default)]
    pub with_conflicts: bool,
}
