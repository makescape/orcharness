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
    /// The configured name or the management ID returned by the listing.
    pub name: String,
    /// The task whose server it is; without it, one of the user's servers.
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
    /// The open task.
    pub task_id: String,
    /// The configured name or the management ID returned for that task.
    pub name: String,
}

/// `harness_mcp_statuses`: the servers of an open task.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpTaskServers {
    /// The open task.
    pub task_id: String,
}

/// `harness_mcp_login_status`, `harness_mcp_login_cancel`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpLoginRef {
    /// The login, as `harness_mcp_login` numbered it.
    pub login: u64,
}

/// `harness_mcp_login_paste`: the URL the browser landed on, pasted by the user when it
/// could not reach this machine.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpLoginPaste {
    /// The login, as `harness_mcp_login` numbered it.
    pub login: u64,
    /// The full URL of the browser's address bar.
    pub url: String,
}

/// A server's status, as OpenCode names them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpStatus {
    /// Connected: its tools are offered.
    Connected,
    /// Not connected yet: the next call connects it.
    Pending,
    /// Turned off for the task (`harness_mcp_disconnect`).
    Disabled,
    /// The connection failed.
    Failed {
        /// Why, in a sentence.
        error: String,
    },
    /// Only a login (`harness_mcp_login`) helps.
    NeedsAuth {
        /// Why the server refused, in a sentence.
        error: String,
    },
}

/// One server of a task (`harness_mcp_statuses`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpServerStatus {
    /// The stable management ID, shared with the settings row and journal.
    pub id: String,
    /// The server's display name, masked when necessary.
    pub name: String,
    /// Where it stands.
    pub status: McpStatus,
}

/// Where a login stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum McpLoginState {
    /// The URL is to open; the browser's return, or a pasted URL, ends it.
    Waiting,
    /// The server holds a credential now.
    Done,
    /// The login failed.
    Failed {
        /// Why, in a sentence.
        error: String,
    },
}

/// A login (`harness_mcp_login` and the methods that follow it).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpLogin {
    /// Its number, to follow, finish or cancel it.
    pub login: u64,
    /// The server signing in.
    pub server: String,
    /// The authorization URL: the client opens or shows it, the harness never does.
    pub url: String,
    /// Where the browser comes back to (a loopback port of the harness's machine).
    pub redirect_uri: String,
    /// How the OAuth client was chosen, in OpenCode's order.
    #[cfg_attr(test, ts(type = r#""static" | "document" | "reused" | "registered""#))]
    pub registration: String,
    /// Where it stands.
    pub state: McpLoginState,
}

/// `harness_mcp_prompt`: one prompt of a server of an open task (`server` and `name` as
/// `harness_mcp_prompts` lists them), with its arguments by name; an optional one left
/// out is not sent.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpPromptCall {
    /// The open task.
    pub task_id: String,
    /// The server, as `harness_mcp_prompts` lists it.
    pub server: String,
    /// The prompt's name.
    pub name: String,
    /// The arguments by name; `None` when the prompt takes none.
    #[serde(default)]
    #[cfg_attr(test, ts(optional = nullable))]
    pub arguments: Option<std::collections::BTreeMap<String, String>>,
}

/// One argument of a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPromptArgument {
    /// The argument's name.
    pub name: String,
    /// What the server says it is, masked and on one line.
    pub description: Option<String>,
    /// `true` when the prompt cannot run without it.
    pub required: bool,
}

/// One prompt of a server of a task (`harness_mcp_prompts`, which answers a list of
/// them). What the server wrote comes masked and on one line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPrompt {
    /// The server's name.
    pub server: String,
    /// The prompt's name.
    pub name: String,
    /// OpenCode's command name, `server:prompt`, each part's characters other than ASCII
    /// letters, digits, `_` and `-` turned into `_`.
    pub command: String,
    /// What the server says it does, masked and on one line.
    pub description: Option<String>,
    /// Its arguments, in the server's order.
    pub arguments: Vec<McpPromptArgument>,
}

/// `harness_mcp_prompt`: the prompt's messages joined, text parts and embedded text
/// resources only, to send as the user's message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpPromptText {
    /// The text to send as the user's message.
    pub text: String,
}

/// `harness_mcp_logout`: whether a credential was stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct McpLogout {
    /// `true` when a credential was removed.
    pub removed: bool,
}
