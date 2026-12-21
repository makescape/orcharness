//! Line format of a transcript: who speaks, and the blocks of what they say.
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who contributed a transcript entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// The user's input.
    User,
    /// A reply or update from the assistant.
    Assistant,
    /// A tool result or other tool output.
    Tool,
    /// A notice or context entry produced by the system.
    System,
}

/// Who ran a tool: orcharness's kernel, or the engine itself (native modes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Executor {
    /// The orcharness runtime executed the tool.
    Harness,
    /// The provider's engine executed the tool in its native mode.
    Engine,
}

/// One typed content block from the transcript projection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// Ordinary message content.
    Text {
        /// Text contributed by the message author.
        text: String,
    },
    /// Plan text shown by the assistant.
    Plan {
        /// Proposed steps as rendered in the conversation.
        text: String,
    },
    /// Reasoning text made available by the engine.
    Reasoning {
        /// Reasoning excerpt included in the projection.
        text: String,
    },
    /// A tool call issued by the assistant.
    #[serde(rename_all = "camelCase")]
    ToolUse {
        /// Tool-use identifier used to correlate the result.
        id: String,
        /// The tool's announced name.
        name: String,
        /// Arguments given in the tool call.
        input: Value,
        /// Component responsible for executing the call.
        executor: Executor,
    },
    /// `status`: `ok`, `error`, `interrupted`, `timed_out`, `crashed`,
    /// `memory_limit`, `cpu_limit`, `denied`, or `no_result` when the turn
    /// ended before the tool returned.
    #[serde(rename_all = "camelCase")]
    ToolResult {
        /// Identifier of the matching tool call.
        tool_use_id: String,
        /// Outcome code for the tool execution.
        status: String,
        /// Captured text output, empty when the result carried none.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        output: String,
        /// Failure reason if the tool returned an error.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
        /// What the cell showed the model (`kernel.image`), by sha256.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<ImageRef>,
    },
    /// Something the conversation needs to make sense of (failed turn,
    /// refusal, declined tool); `kind` is the journal kind it comes from.
    Notice {
        /// Journal event name identifying the kind of notice.
        kind: String,
        /// Text that explains the event to the transcript reader.
        text: String,
    },
    /// One step of a sub-agent: `started` (`text`: its task), `cell` (its code),
    /// `output`, `message`, `finished` (`text`: its report or why it failed).
    #[serde(rename_all = "camelCase")]
    Agent {
        /// Identifier of the sub-agent whose step is shown.
        agent_id: String,
        /// Stage of the sub-agent's work, such as `started` or `finished`.
        step: String,
        /// Engine used to run the sub-agent, when recorded.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        engine: String,
        /// The declared agent it runs as (DEV-ESC-70), on `started`; empty for a bare engine.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        agent: String,
        /// Brief caption supplied for the step.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        /// Task, code, output or report, according to the step.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        text: String,
        /// Whether the step succeeded, when an outcome was recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
    },
}

/// An image a tool showed the model: never its bytes, which stay in the
/// task's scratch directory under their sha256.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageRef {
    /// Hexadecimal SHA-256 digest identifying the image bytes.
    pub sha256: String,
    /// Image media type reported at capture.
    pub mime_type: String,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Optional human-readable caption; empty when none was supplied.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Where the harness kept it, on its own machine: a client of the same machine shows it to the
    /// user. Empty before 0.6.8; the file is gone with the task's scratch directory.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
}

/// A message explicitly sent to the user by the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    /// An in-progress update explicitly sent to the user.
    Progress,
    /// A final reply explicitly sent to the user.
    Final,
}

/// One JSONL transcript record projected from a journal event.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// Version of the transcript record format.
    pub v: u32,
    /// Sequence of the journal event that produced the entry.
    pub seq: i64,
    /// Source event time in Unix milliseconds.
    pub ts_ms: i64,
    /// Turn number, if the source event belongs to a turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<u32>,
    /// Author role used to present the entry in the conversation.
    pub role: Role,
    /// Distinguishes explicit progress and final messages when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<MessageKind>,
    /// Rendered blocks included in this entry.
    pub content: Vec<Block>,
}
