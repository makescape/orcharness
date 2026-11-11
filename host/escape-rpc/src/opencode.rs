//! Native OpenCode: its settings as the window reads and saves them, and the questions
//! a session waits on. Passwords and environment values never come back.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(test, ts(rename = "OpenCodeCustomModel"))]
pub struct CustomModel {
    pub id: String,
    pub name: String,
    pub context: Option<u64>,
}
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, ts(rename = "OpenCodeSettingsView"))]
pub struct View {
    pub enabled: bool,
    pub label: String,
    pub binary_path: String,
    pub server_url: String,
    pub password_set: bool,
    pub environment: Vec<String>,
    pub custom_models: Vec<CustomModel>,
}
#[derive(Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[cfg_attr(test, ts(rename = "OpenCodeSettingsUpdate"))]
pub struct Update {
    pub enabled: bool,
    pub label: String,
    pub binary_path: String,
    pub server_url: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub server_password: Option<String>,
    pub environment: Vec<VariableUpdate>,
    pub custom_models: Vec<CustomModel>,
}
#[derive(Clone, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
#[cfg_attr(test, ts(rename = "OpenCodeVariableUpdate"))]
pub struct VariableUpdate {
    pub name: String,
    #[cfg_attr(test, ts(optional = nullable))]
    pub value: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(rename = "OpenCodeQuestions"))]
pub struct Questions {
    #[cfg_attr(test, ts(type = "unknown[]"))]
    pub forms: Vec<Value>,
}
