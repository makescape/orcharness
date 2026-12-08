//! The MCP servers of a task and the OAuth login of a remote one (issue #136), as a
//! client drives them: each server's status, connecting or turning one off for a task,
//! and a login it starts, follows (the URL to open, then waiting, done or failed),
//! finishes with a pasted return URL, or cancels. A login never starts by itself.
use serde::{Deserialize, Serialize};

/// `harness_mcp_login`, `harness_mcp_logout`: a server of the task `taskId` when given,
/// else one of the user's (its file's, else OpenCode's).
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerRef {
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub task_id: Option<String>,
}

/// `harness_mcp_connect`, `harness_mcp_disconnect`: one server of an open task.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpTaskServer {
    pub task_id: String,
    pub name: String,
}

/// `harness_mcp_statuses`: the servers of an open task.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpTaskServers {
    pub task_id: String,
}

/// `harness_mcp_login_status`, `harness_mcp_login_cancel`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpLoginRef {
    pub login: u64,
}

/// `harness_mcp_login_paste`: the URL the browser landed on, pasted by the user when it
/// could not reach this machine.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpLoginPaste {
    pub login: u64,
    pub url: String,
}

/// A server's status, as OpenCode names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpStatus {
    Connected,
    /// Not connected yet: the next call connects it.
    Pending,
    /// Turned off for the task (`harness_mcp_disconnect`).
    Disabled,
    Failed {
        error: String,
    },
    /// Only a login (`harness_mcp_login`) helps.
    NeedsAuth {
        error: String,
    },
}

/// One server of a task (`harness_mcp_statuses`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    pub name: String,
    pub status: McpStatus,
}

/// Where a login stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpLoginState {
    /// The URL is to open; the browser's return, or a pasted URL, ends it.
    Waiting,
    Done,
    Failed {
        error: String,
    },
}

/// A login (`harness_mcp_login` and the methods that follow it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpLogin {
    pub login: u64,
    pub server: String,
    /// The authorization URL: the client opens or shows it, the harness never does.
    pub url: String,
    /// Where the browser comes back to (a loopback port of the harness's machine).
    pub redirect_uri: String,
    /// How the OAuth client was chosen, in OpenCode's order.
    #[cfg_attr(test, ts(type = r#""static" | "document" | "reused" | "registered""#))]
    pub registration: String,
    pub state: McpLoginState,
}

/// `harness_mcp_logout`: whether a credential was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpLogout {
    pub removed: bool,
}
