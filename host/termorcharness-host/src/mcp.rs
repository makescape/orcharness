//! « Réglages → MCP » (DEV-ESC-64): the user's servers of this machine, kept by
//! `termorcharness-core` in `mcp.json` of its data directory (OpenCode's shape) or read
//! from OpenCode's own files, and those its projects declare, read only with their trust. Nothing here gives a server to an engine: a session
//! reaches them from its kernel by `termorcharness.mcp`, a card per call.
use crate::HarnessHost;
use serde_json::Value;
use std::path::{Path, PathBuf};
use termorcharness_core::harness::{McpProbe, McpSettings};

/// Projects the window names (its recent folders), at most this many.
pub const MAX_FOLDERS: usize = 64;
/// The JSON of one server, as one of OpenCode's `mcp.servers`.
const MAX_CONFIG: usize = 64 * 1024;

/// A server's name, checked at the border like the harness does.
pub fn server_name(value: &str) -> Result<String, String> {
    match termorcharness_core::mcp::valid_server_name(value) {
        true => Ok(value.to_owned()),
        false => Err(format!(
            "nom de serveur invalide « {value} » : lettres, chiffres, - et _, 64 au plus"
        )),
    }
}

/// One server of `mcp.servers`: an object of reasonable size.
pub fn server_config(value: Value) -> Result<Value, String> {
    let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len());
    if !value.is_object() || size > MAX_CONFIG {
        return Err("configuration de serveur invalide : un objet JSON est attendu".into());
    }
    Ok(value)
}

/// The folders whose projects the window lists, absolute; the others are ignored.
pub fn folders(values: Vec<String>) -> Vec<PathBuf> {
    values
        .into_iter()
        .filter(|v| v.len() <= 4096 && !v.contains('\0'))
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .take(MAX_FOLDERS)
        .collect()
}

impl HarnessHost {
    pub fn mcp_settings(&self, folders: &[PathBuf]) -> Result<McpSettings, String> {
        let harness = &self.ready_ref()?.harness;
        let folders: Vec<&Path> = folders.iter().map(PathBuf::as_path).collect();
        harness.mcp_settings(&folders).map_err(|e| e.to_string())
    }

    pub fn add_mcp_server(&self, name: &str, config: &Value) -> Result<(), String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .add_mcp_server(name, config)
            .map_err(|e| e.to_string())
    }

    pub fn remove_mcp_server(&self, name: &str) -> Result<(), String> {
        let harness = &self.ready_ref()?.harness;
        harness.remove_mcp_server(name).map_err(|e| e.to_string())
    }

    pub fn enable_mcp_server(&self, name: &str, enabled: bool) -> Result<(), String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .enable_mcp_server(name, enabled)
            .map_err(|e| e.to_string())
    }

    /// Reaches the server outside any task (its variables, its bounds) for its tools.
    pub fn probe_mcp_server(&self, name: &str) -> Result<McpProbe, String> {
        let harness = &self.ready_ref()?.harness;
        harness.probe_mcp_server(name).map_err(|e| e.to_string())
    }
}
