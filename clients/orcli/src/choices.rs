//! The last engine and the per-engine choices recorded by the interface.
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

pub fn path() -> Option<PathBuf> {
    crate::install::home()
        .ok()
        .map(|home| home.join("last.json"))
}

pub fn read(path: Option<&Path>) -> Value {
    path.and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// Keep Bash on the saved provider even if unavailable. Other harnesses can fall back
/// to the first engine they enabled.
pub fn engine(engines: &[Value], last: Option<&str>, bash: bool) -> Option<String> {
    let usable = || engines.iter().filter(|engine| engine["enabled"] != false);
    engines
        .iter()
        .find(|engine| {
            last.is_some() && engine["id"].as_str() == last && (bash || engine["enabled"] != false)
        })
        .or_else(|| usable().next())
        .and_then(|engine| engine["id"].as_str())
        .map(str::to_owned)
}
