//! The MCP servers of a task and the OAuth login of a remote one (issue #136), as a
//! client drives them: each server's status, connecting or turning one off for a task,
//! and a login it starts, follows (the URL to open, then waiting, done or failed),
//! finishes with a pasted return URL, or cancels. A login never starts by itself.
use serde::{Deserialize, Serialize};

/// `harness_mcp_login`, `harness_mcp_logout`: a server of the task `taskId` when given,
/// else one of the user's (its file's, else OpenCode's, else an agent's own).
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerRef {
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub task_id: Option<String>,
    /// Without `taskId` only: the `source` of one row of `harness_mcp_servers`
    /// (`claude`, `codex`, `opencode`, `user`), needed when two agents declare the name
    /// differently.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub source: Option<String>,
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

/// `harness_mcp_prompt`: one prompt of a server of an open task (`server` and `name` as
/// `harness_mcp_prompts` lists them), with its arguments by name; an optional one left
/// out is not sent.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpPromptCall {
    pub task_id: String,
    pub server: String,
    pub name: String,
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub arguments: Option<std::collections::BTreeMap<String, String>>,
}

/// One argument of a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPromptArgument {
    pub name: String,
    pub description: Option<String>,
    pub required: bool,
}

/// One prompt of a server of a task (`harness_mcp_prompts`, which answers a list of
/// them). What the server wrote comes masked and on one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPrompt {
    pub server: String,
    pub name: String,
    /// OpenCode's command name, `server:prompt`, each part's characters other than ASCII
    /// letters, digits, `_` and `-` turned into `_`.
    pub command: String,
    pub description: Option<String>,
    pub arguments: Vec<McpPromptArgument>,
}

/// `harness_mcp_prompt`: the prompt's messages joined, text parts and embedded text
/// resources only, to send as the user's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPromptText {
    pub text: String,
}

/// `harness_mcp_logout`: whether a credential was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpLogout {
    pub removed: bool,
}
