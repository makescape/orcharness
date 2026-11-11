//! A task as the window lists it, a fork of one, and the files joined to a consigne.
use serde::{Deserialize, Serialize};

/// Life of a desktop task, as the window shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
    /// Worktree and engine are being prepared; the kernel waits for the first cell.
    Starting,
    /// A turn is running.
    Running,
    /// Waiting for the next consigne.
    Idle,
    /// The task could not start; nothing runs.
    Failed,
    /// Kernel, if any, and engine stopped; the worktree is kept.
    Closed,
}

/// State of a task as the window lists it after a reload.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct TaskView {
    pub task_id: String,
    pub repo: String,
    pub engine: &'static str,
    /// The Claude account it runs on; absent for Codex.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub account: Option<String>,
    /// The provider instance it runs on (`providers`), from its engine and account.
    pub instance: String,
    pub state: TaskState,
    pub error: Option<String>,
}

/// A task forked from a checkpoint of another (DEV-ESC-81), closed until its first message.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ForkView {
    pub task_id: String,
    /// The task it was forked from.
    pub source: String,
    /// The commit of the checkpoint it starts from.
    pub checkpoint: String,
    /// The turn that checkpoint closed, 0 for the start of the source; `None` for what a
    /// restore made.
    pub turn: Option<u32>,
    /// The repository of the source for a worktree; its own folder for a session without
    /// a project.
    pub repo: String,
    /// A worktree of the source's repository, or a folder of its own.
    pub worktree: bool,
}

/// As the window sends it: `content` is the data URL of a `FileReader`.
#[derive(Debug, Deserialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
pub struct AttachmentInput {
    pub name: String,
    pub content: String,
}
