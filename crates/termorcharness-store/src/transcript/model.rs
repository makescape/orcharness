//! Line format of a transcript: who speaks, and the blocks of what they say.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
    Tool,
    System,
}

/// Who ran a tool: termorcharness's kernel, or the engine itself (native modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Executor {
    Harness,
    Engine,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    Text {
        text: String,
    },
    Plan {
        text: String,
    },
    Reasoning {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    ToolUse {
        id: String,
        name: String,
        input: Value,
        executor: Executor,
    },
    /// `status`: `ok`, `error`, `interrupted`, `timed_out`, `crashed`,
    /// `memory_limit`, `cpu_limit`, `denied`, or `no_result` when the turn
    /// ended before the tool returned.
    #[serde(rename_all = "camelCase")]
    ToolResult {
        tool_use_id: String,
        status: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        output: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// What the cell showed the model (`kernel.image`), by sha256.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    /// Something the conversation needs to make sense of (failed turn,
    /// refusal, declined tool); `kind` is the journal kind it comes from.
    Notice {
        kind: String,
        text: String,
    },
    /// One step of a sub-agent: `started` (`text`: its task), `cell` (its code),
    /// `output`, `message`, `finished` (`text`: its report or why it failed).
    #[serde(rename_all = "camelCase")]
    Agent {
        agent_id: String,
        step: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        engine: String,
        /// The declared agent it runs as (DEV-ESC-70), on `started`; empty for a bare engine.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        agent: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
    },
}

/// An image a tool showed the model: never its bytes, which stay in the
/// task's scratch directory under their sha256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    pub sha256: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
}

/// A message explicitly sent to the user by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    Progress,
    Final,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub v: u32,
    pub seq: i64,
    pub ts_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    pub role: Role,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageKind>,
    pub content: Vec<Block>,
}
