//! A session with no way out but its model (`offline` of `harness_start`), for reading what a
//! stranger wrote: a pull request can hide instructions, and what it makes an agent say must
//! not leave with the project's code.
//!
//! Plan alone keeps the web (`permissions.rs`), the user's MCP servers and the sub-agents'
//! own search. Here, for the life of the session, a reopening included:
//!
//! - no page and no search: the helper is not given, and the host refuses the call all the
//!   same ([`allows`] is a closed list: a method added later is refused until it is named);
//! - no connection of a cell or of a command it starts, this machine's own servers included;
//! - no sub-agent, no worker, no MCP server (declared, or held by the client), no command of
//!   the host, no credential;
//! - nothing the project declares (skills, MCP servers, agents), and no card about it. Its
//!   rules are read as in any session: open the project on content that is trusted, and give
//!   the rest as an additional folder.
//!
//! The user's own skills and hooks stay: they are the user's, not the project's, and a hook
//! that guards a call must keep guarding it. The engine still talks to its provider.

use super::{kernel_confined, Harness, HarnessError, Identity, Start, Task};
use crate::engine::Engine;
use crate::permissions::PermissionMode;
use orcharness_kernel_python::DirectoryGrant;
use orcharness_kernel_sandbox as sandbox;
use serde_json::Value;
use std::path::Path;

/// Said when another mode is asked of an offline session.
pub(in crate::harness) const PLAN_ONLY: &str =
    "an offline session stays in Plan mode: start another one to change something";

/// The engines whose own tools are known to be off in orcharness mode, by their registry id.
pub const ENGINES: [&str; 2] = ["claude", "codex"];

/// What the kernel of an offline session may still ask the host: reading and saying.
const ALLOWED: [&str; 13] = [
    "env.info",
    "search.grep",
    "guide.read",
    "skill.load",
    "image.show",
    "chat.say",
    "problem.report",
    // Commands run in the same sandbox as the cell, without a network either.
    "rlm.job_start",
    "rlm.job_status",
    "rlm.job_wait",
    "rlm.job_tail",
    "rlm.job_cancel",
    // Refused by Plan, with the words that say so.
    "fs.write",
];

pub(in crate::harness) fn allows(method: &str) -> bool {
    ALLOWED.contains(&method)
}

pub(in crate::harness) fn refusal(method: &str) -> String {
    let what = method.chars().take(64).collect::<String>();
    format!(
        "{what:?} is refused: this session is offline, it has no web, no MCP server and no way \
         out of this machine. Work from the files you can read."
    )
}

/// `offline` of a `task.created`. A value that is not one is no session to guess about.
pub(in crate::harness) fn journaled(created: &Value) -> Result<bool, HarnessError> {
    match created.get("offline") {
        None => Ok(false),
        Some(Value::Bool(offline)) => Ok(*offline),
        Some(_) => Err(HarnessError::Reopen("invalid offline session".into())),
    }
}

/// Whether this machine can cut the network of a cell: a real sandbox around it, whole.
pub fn available() -> bool {
    cfg!(unix)
        && kernel_confined(PermissionMode::Plan)
        && sandbox::host_reason().is_none()
        && sandbox::partial_reason().is_none()
        && sandbox::backend().is_some_and(|backend| backend != sandbox::CONTAINER)
}

impl Task {
    /// The session has no way out but its model.
    pub fn is_offline(&self) -> bool {
        self.offline
    }
}

impl Harness {
    /// Creates an offline session in place in `folder`, which it only reads, with
    /// `directories` read beside it.
    pub fn create_offline_task(
        &self,
        folder: &Path,
        task_id: &str,
        identity: Identity,
        directories: Vec<DirectoryGrant>,
    ) -> Result<Task, HarnessError> {
        let mut start = Start::new(PermissionMode::Plan, identity);
        self.check_offline(start.mode)?;
        if !directories.is_empty() {
            self.check_extra_directories(folder, start.mode, &directories)?;
        }
        start.held.extra = directories;
        start.held.offline = true;
        self.create_folder_start(folder, task_id, start)
    }

    /// The promise still holds here: at the start, at a reopening and before each turn.
    pub fn check_offline(&self, mode: PermissionMode) -> Result<(), HarnessError> {
        if mode != PermissionMode::Plan {
            return Err(HarnessError::Plan(PLAN_ONLY.into()));
        }
        if !available() {
            return Err(HarnessError::Plan(
                "this machine cannot cut the network of an offline session".into(),
            ));
        }
        Ok(())
    }

    /// Before each turn, on the engine that will run it, whatever switched it since the start.
    pub(in crate::harness) fn check_offline_turn(
        &self,
        task: &Task,
        engine: &dyn Engine,
    ) -> Result<(), HarnessError> {
        if !task.offline {
            return Ok(());
        }
        self.check_offline(task.mode)?;
        if engine.uses_native_tools() || !ENGINES.contains(&engine.id()) {
            return Err(HarnessError::Plan(
                "an offline session runs on Codex or Claude Code only".into(),
            ));
        }
        Ok(())
    }

    /// Whether `task_id` was started offline, from its journal.
    pub fn task_offline(&self, task_id: &str) -> Result<bool, HarnessError> {
        let events = self.journal.task_kinds(&[task_id], &["task.created"])?;
        events
            .first()
            .map_or(Ok(false), |created| journaled(&created.payload))
    }
}
