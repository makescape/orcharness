//! « Réglages → MCP » (DEV-ESC-64): the user's servers of this machine, kept by
//! `termorcharness-core` in `mcp.json` of its data directory (OpenCode's shape) or read
//! from OpenCode's own files, and those its projects declare, read only with their trust. A session
//! reaches them from its kernel by `tools.<server>.<tool>(...)`, under the user's MCP permission rules.
use crate::providers::vault::Vault;
use crate::HarnessHost;
use serde_json::Value;
use std::path::{Path, PathBuf};
use termorcharness_core::engine_env::SecretValue;
use termorcharness_core::harness::{McpLoginView, McpProbe, McpSettings};
use termorcharness_core::mcp::{CredentialStore, LoginState, Registration, Status};
use termorcharness_rpc::mcp::{McpLogin, McpLoginState, McpLogout, McpServerStatus, McpStatus};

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

/// Where a user's server outside a task is declared, when a client picks it: one of the
/// sources `harness_mcp_servers` lists for the user's own files.
pub fn server_source(value: Option<String>) -> Result<Option<String>, String> {
    match value.as_deref() {
        None | Some("claude" | "codex" | "opencode" | "user") => Ok(value),
        Some(_) => Err("source invalide : claude, codex, opencode ou user".into()),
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

    /// Reaches the server outside any task (its variables, its bounds) for its tools;
    /// `source` picks among the rows of one name.
    pub fn probe_mcp_server(&self, name: &str, source: Option<&str>) -> Result<McpProbe, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .probe_mcp_server(name, source)
            .map_err(|e| e.to_string())
    }
}

/// Remote MCP servers' OAuth credentials in the machine's vault (the instances' API keys'
/// and the secret broker's): the macOS keychain, else private files of `<data>/secrets/`
/// (0700 folder, 0600 files, not encrypted), one JSON value per server under
/// `mcp-oauth-<16 hex>` ([`termorcharness_mcp::credential_reference`]).
#[derive(Debug)]
pub(crate) struct McpVault(pub(crate) Vault);

impl CredentialStore for McpVault {
    fn get(&self, reference: &str) -> Result<Option<String>, String> {
        Ok(self
            .0
            .get(reference)?
            .map(|value| value.expose().to_owned()))
    }

    fn put(&self, reference: &str, value: &str) -> Result<(), String> {
        self.0.put(reference, &SecretValue::new(value.to_owned()))
    }

    fn remove(&self, reference: &str) -> Result<bool, String> {
        self.0.remove(reference)
    }
}

fn status(status: Status) -> McpStatus {
    match status {
        Status::Connected => McpStatus::Connected,
        Status::Pending => McpStatus::Pending,
        Status::Disabled => McpStatus::Disabled,
        Status::Failed { error } => McpStatus::Failed { error },
        Status::NeedsAuth { error } => McpStatus::NeedsAuth { error },
    }
}

fn login(view: McpLoginView) -> McpLogin {
    let registration = match view.registration {
        Registration::Static => "static",
        Registration::Document => "document",
        Registration::Reused => "reused",
        Registration::Registered => "registered",
    };
    McpLogin {
        login: view.login,
        server: view.server,
        url: view.url,
        redirect_uri: view.redirect_uri,
        registration: registration.to_owned(),
        state: match view.state {
            LoginState::Waiting => McpLoginState::Waiting,
            LoginState::Done => McpLoginState::Done,
            LoginState::Failed { error } => McpLoginState::Failed { error },
        },
    }
}

impl HarnessHost {
    pub fn mcp_statuses(&self, task: &str) -> Result<Vec<McpServerStatus>, String> {
        let harness = &self.ready_ref()?.harness;
        let statuses = harness.mcp_statuses(task).map_err(|e| e.to_string())?;
        Ok(statuses
            .into_iter()
            .map(|s| McpServerStatus {
                name: s.name,
                status: status(s.status),
            })
            .collect())
    }

    /// Turns `name` of `task` on at once (a running turn's next use connects it), then,
    /// between turns, connects it on the task's thread and answers its real status
    /// (issue #156).
    pub fn mcp_connect(&self, task: &str, name: &str) -> Result<McpStatus, String> {
        let harness = &self.ready_ref()?.harness;
        let switched = harness.mcp_connect(task, name).map_err(|e| e.to_string())?;
        Ok(status(
            self.mcp_connect_now(task, name)?.unwrap_or(switched),
        ))
    }

    pub fn mcp_disconnect(&self, task: &str, name: &str) -> Result<McpStatus, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_disconnect(task, name)
            .map(status)
            .map_err(|e| e.to_string())
    }

    pub fn mcp_login(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
    ) -> Result<McpLogin, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_login(name, task, source)
            .map(login)
            .map_err(|e| e.to_string())
    }

    pub fn mcp_login_status(&self, id: u64) -> Result<McpLogin, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_login_status(id)
            .map(login)
            .map_err(|e| e.to_string())
    }

    pub fn mcp_login_paste(&self, id: u64, url: &str) -> Result<McpLogin, String> {
        if url.len() > MAX_CONFIG || url.contains('\0') {
            return Err("adresse de retour invalide".into());
        }
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_login_paste(id, url)
            .map(login)
            .map_err(|e| e.to_string())
    }

    pub fn mcp_login_cancel(&self, id: u64) -> Result<McpLogin, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_login_cancel(id)
            .map(login)
            .map_err(|e| e.to_string())
    }

    pub fn mcp_logout(
        &self,
        name: &str,
        task: Option<&str>,
        source: Option<&str>,
    ) -> Result<McpLogout, String> {
        let harness = &self.ready_ref()?.harness;
        harness
            .mcp_logout(name, task, source)
            .map(|removed| McpLogout { removed })
            .map_err(|e| e.to_string())
    }
}
