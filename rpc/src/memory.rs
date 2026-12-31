//! Notes kept between sessions (`memoryProtocol`): what the user wrote or approved, given as
//! facts to the next sessions of a project or of all of them, whatever the harness and the
//! engine. An agent only proposes one, and no model reads it before the user agrees.
//!
//! A refusal starts with its code: `memory_off`, `memory_secret`, `memory_text`, `memory_full`,
//! `memory_copy` (another project keeps the note too), `memory_version` and `memory_suspended`
//! (read the notes again), `memory_busy` (try again), `memory_unreadable`, `memory_invalid`,
//! `memory_refused`, `memory_failed`. It never repeats a note's text.
use serde::{Deserialize, Serialize};

/// The notes in `harness_status`. Absent from an older host.
#[derive(Debug, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryCapabilities {
    /// Version 1 serves the `harness_memory*` methods, whatever `memoryNotes` says. For Bash:
    /// it gives its sessions the notes of the Kernel beside it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub memory_protocol: Option<u32>,
    /// Notes are given and kept (flag `memory.notes`). Off, those kept are read and forgotten.
    /// Absent from Bash, which follows the Kernel.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub memory_notes: Option<bool>,
}

/// Where a note holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MemoryScopeName {
    /// Every project of the user.
    User,
    /// One project, all its worktrees included.
    Project,
}

/// `harness_memory`: every note, or those of the user and of one project.
#[derive(Debug, Default, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryQuery {
    /// Any folder of the project.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder: Option<String>,
}

/// `harness_memory_add`: a note the user wrote, answered as a [`MemoryNote`].
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryAdd {
    /// Drawn by the client, 8 to 200 bytes: sent again, the same note answers.
    pub key: String,
    /// Where it holds.
    pub scope: MemoryScopeName,
    /// Any folder of the project. For a note of the user, the one whose secrets it is checked
    /// against.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder: Option<String>,
    /// One line, 1024 bytes at most.
    pub text: String,
}

/// What the user decides about a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MemoryDecision {
    /// Give it from now on, a proposal or a note already kept.
    Approve,
    /// Erase a proposal or a suspended note.
    Refuse,
    /// The same as `approve`, for a note that waits to be read again.
    Confirm,
}

/// `harness_memory_decide`, about the version the user read. Sent again, it answers what the
/// note became.
#[derive(Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryDecide {
    /// The note.
    pub id: String,
    /// The version read.
    pub version: u64,
    /// The decision.
    pub decision: MemoryDecision,
    /// The user's own wording: also how a note already kept is corrected.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
    /// Another scope.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub scope: Option<MemoryScopeName>,
    /// Any folder of the project, for a note of the user that becomes a project's, or for one
    /// of the two copies `harness_memory_resume` leaves.
    #[serde(default)]
    #[cfg_attr(test, ts(optional))]
    pub folder: Option<String>,
}

/// `harness_memory_forget`: erases these notes wherever they are.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryForget {
    /// 1 to 200 notes.
    pub ids: Vec<String>,
}

/// `harness_memory_resume`: copies the notes of a project that is no longer at its path,
/// answered as the [`MemoryScope`] of the new one. Each is given once approved.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MemoryResume {
    /// `project` of the scope they are kept under.
    pub project: String,
    /// Any folder of the project as it is now.
    pub folder: String,
}

/// The answer of `harness_memory`.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryView {
    /// Notes are given and kept (flag `memory.notes`).
    pub enabled: bool,
    /// The project of the folder asked about; absent without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub project: Option<String>,
    /// The user's first, then the projects by path.
    pub scopes: Vec<MemoryScope>,
    /// Files that cannot be read: their notes are not given, and nothing is written there.
    pub unreadable: Vec<String>,
}

/// The notes of the user, or of one project.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryScope {
    /// Whose notes these are.
    pub scope: MemoryScopeName,
    /// The project's folder.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub project: Option<String>,
    /// `false`: nothing is at that path any more; `harness_memory_resume` brings the notes on.
    pub present: bool,
    /// Bytes of the notes given.
    pub used: u64,
    /// Bytes given at most.
    pub limit: u64,
    /// Oldest first.
    pub notes: Vec<MemoryNote>,
}

/// Where a note stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MemoryState {
    /// Proposed by an agent: no model has it.
    Proposed,
    /// Given to the sessions of its scope.
    Active,
    /// Not confirmed for 90 days: no longer given.
    Stale,
    /// Approved once, no longer given until the user reads it again (`why`).
    Suspended,
}

/// Why a note is suspended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub enum MemorySuspended {
    /// Something else than Orcharness changed the file.
    File,
    /// Another folder is at the project's path.
    Folder,
    /// This disk cannot tell a folder from its replacement: asked at each launch.
    Launch,
    /// Brought from the path the project had before.
    Moved,
}

/// One note.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryNote {
    /// Its identifier.
    pub id: String,
    /// Changes with its text: a decision names the one that was read.
    pub version: u64,
    /// Word for word. What a changed file hid in it is escaped, and refused if approved.
    pub text: String,
    /// Where it stands.
    pub state: MemoryState,
    /// For a suspended one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub why: Option<MemorySuspended>,
    /// Who wrote it, and after what.
    pub origin: MemoryOrigin,
    /// Unix milliseconds.
    pub created_ms: i64,
    /// Its last approval.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub confirmed_ms: Option<i64>,
    /// When it stops being given; for a proposal, when it is erased.
    pub until_ms: i64,
    /// The note a proposal corrects.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub replaces: Option<MemoryReplaced>,
}

/// The note a proposal corrects.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryReplaced {
    /// Its identifier.
    pub id: String,
    /// The text approving the correction erases; absent once it is gone.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub text: Option<String>,
}

/// Who wrote a note.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryOrigin {
    /// `false`: the user.
    pub agent: bool,
    /// The session it was proposed in.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub session: Option<MemoryRecipient>,
    /// The engine that proposed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub engine: Option<String>,
    /// The turn it was proposed in.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub turn: Option<u32>,
    /// What that session had received from outside its project: a page, a search, an MCP
    /// server, a file.
    pub sources: Vec<String>,
    /// `false`: its harness does not record what a session reads, so an empty `sources` says
    /// nothing.
    pub sources_known: bool,
}

/// A session, in one of the two harnesses.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryRecipient {
    /// `kernel` or `bash`.
    pub harness: String,
    /// Its identifier in that harness.
    pub task_id: String,
}

/// The answer of `harness_memory_decide`.
#[derive(Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryDecided {
    /// The note as it is now; absent once refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub note: Option<MemoryNote>,
    /// It is no longer kept.
    pub refused: bool,
}

/// The answer of `harness_memory_forget`.
#[derive(Debug, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MemoryForgotten {
    /// Notes erased now: 0 when asked again.
    pub forgotten: u32,
    /// Sessions that may keep their text: those it was given to, and the one that proposed it.
    /// A deleted session of the Kernel is no longer named.
    pub sessions: Vec<MemoryRecipient>,
    /// Files that cannot be read, where one of these notes may still be.
    pub unreadable: u32,
}
