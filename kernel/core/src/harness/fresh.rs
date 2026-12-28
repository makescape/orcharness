//! A new provider conversation in the same task. Only model-facing projections
//! are cut. Costs, permissions, taint, the visible history and turn edits still
//! belong to the whole task.
use super::{Harness, HarnessError, Task};
use crate::permissions::PermissionMode;
use orcharness_kernel_store::{journal::Event, turn_edits::TurnEdits};

#[cfg(test)]
mod tests;

/// What the operator saw and the Claude provider identity the host resolved.
pub struct FreshContext<'a> {
    /// Last completed turn visible in the thread.
    pub turn: u32,
    /// Journal sequence and time of the thread's creation.
    pub created: (i64, i64),
    /// No account or provider switch may accompany a fresh message.
    pub account: &'a str,
    /// The provider instance that will receive the message.
    pub instance: &'a str,
}

fn refused(why: &str) -> HarnessError {
    HarnessError::Mail(format!("fresh context: {why}"))
}

impl FreshContext<'_> {
    fn check(&self, events: &[Event]) -> Result<(), HarnessError> {
        let changed = || refused("the session or its last turn changed: reload the session");
        let mut starts = events.iter().filter(|e| e.kind == "task.created");
        let created = starts.next().ok_or_else(changed)?;
        if self.turn == 0
            || self.created != (created.seq, created.ts_ms)
            || starts.next().is_some()
            || super::checkpoints::pending_restore(events).is_some()
        {
            return Err(changed());
        }
        super::assembly_recovery::ensure_resolved(events)?;
        if let Some(reason) = super::checkpoints::busy(events) {
            return Err(refused(&reason));
        }
        let edits = TurnEdits::read(events);
        let last = events
            .iter()
            .rfind(|event| event.kind == "turn.started" && edits.keeps(event))
            .ok_or_else(changed)?;
        if last.turn != Some(self.turn)
            || !events
                .iter()
                .any(|e| e.seq > last.seq && e.turn == last.turn && e.kind == "turn.finished")
        {
            return Err(changed());
        }
        if super::resume::last_engine(events) != Some("claude")
            || super::resume::journaled_account(events) != self.account
            || super::resume::journaled_instance(events) != Some(self.instance)
            || events
                .iter()
                .rfind(|e| e.kind == "engine.claude.isolation")
                .is_none_or(|e| e.payload["isolation"] != "kernel")
        {
            return Err(refused(
                "use the current isolated Claude account and instance",
            ));
        }
        if !created.payload["worker"].is_null()
            || !created.payload["system"].is_null()
            || !created.payload["worktreeReader"].is_null()
            || events.iter().any(|e| {
                e.kind.starts_with("mission.")
                    || e.kind == "task.workers" && e.payload["enabled"] == true
            })
        {
            return Err(refused(
                "only independent sessions without workers are supported",
            ));
        }
        if super::goal::GoalState::fold(events).is_some_and(|goal| goal.status.open())
            || super::resume::journaled_mode(events) == PermissionMode::Plan
            || super::decision::left_question(events).is_some()
        {
            return Err(refused("finish the goal, plan or question first"));
        }
        let finished: std::collections::HashSet<_> = events
            .iter()
            .filter(|event| event.kind == "kernel.job_finished")
            .filter_map(|event| event.payload["id"].as_str())
            .collect();
        if events.iter().any(|start| {
            start.kind == "kernel.job_started"
                && start.payload["id"]
                    .as_str()
                    .is_none_or(|id| !finished.contains(id))
        }) || !super::rlm::pending_jobs(events, false).is_empty()
            || events
                .iter()
                .rfind(|event| {
                    matches!(
                        event.kind.as_str(),
                        "user.shell_requested" | "user.shell_result"
                    )
                })
                .is_some_and(|event| event.kind == "user.shell_requested")
        {
            return Err(refused("finish and review the background commands first"));
        }
        Ok(())
    }
}

/// The admission, not its first turn, is the durable boundary. It survives a
/// crash before dispatch and taking that turn back, including a failed start.
pub(super) fn boundary(event: &Event) -> bool {
    event.kind == "turn.queued_by_user" && event.payload["freshContext"] == true
}

pub(super) fn conversation(events: &[Event]) -> &[Event] {
    &events[events.iter().rposition(boundary).unwrap_or(0)..]
}

/// A fork may have chosen a point *before* the boundary. Filter its recap
/// against the full journal, never its accounting of files and taint.
pub(super) fn fork<'a>(all: &[Event], until: &'a [Event]) -> &'a [Event] {
    match all.iter().rfind(|event| boundary(event)) {
        Some(start) => &until[until.partition_point(|event| event.seq < start.seq)..],
        None => until,
    }
}

impl Harness {
    /// Keep a running turn out between the validation and commit. The journal
    /// transaction also checks for another admission, edit or session change.
    pub fn queue_fresh_turn(
        &self,
        task: &str,
        key: &str,
        digest: &str,
        mut request: serde_json::Value,
        guard: FreshContext<'_>,
    ) -> Result<(Event, bool), HarnessError> {
        orcharness_kernel_git::validate_task_id(task)?;
        if request["attended"] != true
            || request["admissionId"].as_str().is_none_or(str::is_empty)
            || request["consigne"]
                .as_str()
                .is_none_or(|text| text.trim().is_empty())
        {
            return Err(refused("an attended message is required"));
        }
        if self.journal.is_ephemeral(task) || self.shells().contains(task) {
            return Err(refused("wait for a persistent idle session"));
        }
        let _idle = super::turn::running::none_runs(&self.scratch(task)?)?
            .ok_or_else(|| refused("the agent is still working"))?;
        let events = self.journal.task_events(task)?;
        guard.check(&events)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused("unknown session"))?;
        for field in ["repo", "worktree"] {
            let path = created.payload[field]
                .as_str()
                .map(std::path::Path::new)
                .filter(|path| path.is_absolute())
                .ok_or_else(|| refused("the original folder could not be verified"))?;
            if !super::placement::exists(path).map_err(HarnessError::Reopen)? {
                return Err(refused("restore the original folder before sending"));
            }
        }
        request["freshContext"] = true.into();
        let seq = events.last().ok_or_else(|| refused("unknown session"))?.seq;
        self.queue_user_turn_at(task, key, digest, request, Some(seq))
    }

    /// A host left open with an old engine must not reuse it, even after a
    /// failed admission whose reply may have been lost.
    pub fn check_conversation(&self, task: &Task) -> Result<(), HarnessError> {
        if self.journal.fresh_admission(&task.id)? != task.fresh_admission {
            return Err(refused("the conversation changed: reopen the session"));
        }
        Ok(())
    }
}

impl Task {
    /// Called only after dropping the engine of the previous conversation.
    pub fn begin_fresh_context(&mut self, admission: String) {
        self.fresh_admission = Some(admission);
        self.note = None;
    }
}
