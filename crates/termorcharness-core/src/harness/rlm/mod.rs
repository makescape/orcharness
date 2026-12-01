//! Background commands of the kernel (`kernel.jobs`). The task thread owns their journal
//! and lifecycle.
mod jobs;
pub(super) use jobs::shown_command;

use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use std::collections::HashSet;
use termorcharness_store::journal::Event;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) jobs: jobs::Jobs,
    pub(super) job_wait_noticed: bool,
    pub(super) variables: RetiredVariables, // RETIRED(wp6): read by `rebase/mod.rs` only
}

/// RETIRED(wp6): the kernel keeps no variables for a restart any more; this holds
/// nothing and stays only while `rebase/mod.rs` still discards it.
#[derive(Default)]
pub(super) struct RetiredVariables;

impl RetiredVariables {
    pub(super) fn discard(&mut self) {} // RETIRED(wp6)
}

impl Harness {
    /// RETIRED(wp6): `kernel.rlm` is gone; always false, for the host and mail callers left.
    pub fn rlm_enabled(&self) -> bool {
        false
    }

    /// RETIRED(wp6): the RLM saved state is gone; kept for `rebase/mod.rs` only.
    pub(super) fn invalidate_rlm_state(
        &self,
        _task: &mut Task,
        _epoch: i64,
    ) -> Result<(), HarnessError> {
        Ok(())
    }

    fn jobs_flag(&self) -> bool {
        self.config.flags.on(Flag::KernelJobs)
    }

    /// `termorcharness.run` is in the kernel: asked for, and a backend whose process-tree cleanup
    /// was validated.
    pub fn jobs_enabled(&self) -> bool {
        self.jobs_flag() && jobs::supported()
    }

    pub fn rlm_wake_pending(&self, task: &str) -> Result<bool, HarnessError> {
        if !self.jobs_flag() || !self.job_wake_allowed(task)? {
            return Ok(false);
        }
        Ok(!pending_jobs(&self.journal().task_events(task)?, true).is_empty())
    }

    pub(super) fn rlm_job_prompt(&self, task: &str) -> Result<(Vec<String>, String), HarnessError> {
        if !self.jobs_flag() {
            return Ok(Default::default());
        }
        let events = self.journal().task_events(task)?;
        let pending = pending_jobs(&events, false);
        if pending.is_empty() {
            return Ok(Default::default());
        }
        Ok(finished_note(
            pending,
            "[Termorcharness background commands finished]\n",
        ))
    }

    /// The commands that ended while the turn went on, told with the result of the cell
    /// that follows (`kernel.jobs_noticed`): the model hears of them without waiting for
    /// its next turn, and neither a wake nor the next turn tells them again.
    pub(super) fn rlm_job_notices(
        &self,
        task: &str,
        turn: u32,
    ) -> Result<Option<String>, HarnessError> {
        if !self.jobs_flag() {
            return Ok(None);
        }
        let events = self.journal().task_events(task)?;
        let (ids, note) = finished_note(
            pending_jobs(&events, false),
            "[termorcharness] Background commands finished:\n",
        );
        if ids.is_empty() {
            return Ok(None);
        }
        self.record(
            task,
            Some(turn),
            "kernel.jobs_noticed",
            serde_json::json!({ "ids": ids }),
        )?;
        Ok(Some(note))
    }
}

/// At most 32 commands, each with its status and exit code.
fn finished_note(pending: Vec<&Event>, title: &str) -> (Vec<String>, String) {
    let mut ids = Vec::new();
    let mut note = String::from(title);
    for event in pending.into_iter().take(32) {
        if let (Some(id), Some(status)) = (
            event.payload["id"].as_str(),
            event.payload["status"].as_str(),
        ) {
            ids.push(id.to_owned());
            let exit = event.payload["exitCode"]
                .as_i64()
                .map(|code| format!(" (exit {code})"))
                .unwrap_or_default();
            note.push_str(&format!(
                "- {id}: {status}{exit}. To inspect retained output, use termorcharness.job({id:?}).tail().\n"
            ));
        }
    }
    (ids, note)
}

pub(super) fn pending_jobs(events: &[Event], automatic: bool) -> Vec<&Event> {
    let consumed: HashSet<_> = events
        .iter()
        .filter(|event| {
            matches!(
                event.kind.as_str(),
                "turn.prompt_accepted" | "turn.finished"
            )
        })
        .filter_map(|event| event.turn)
        .collect();
    let seen: HashSet<_> = events
        .iter()
        .filter(|event| {
            event.kind == "turn.started" && event.turn.is_some_and(|turn| consumed.contains(&turn))
                || automatic && matches!(event.kind.as_str(), "mail.wake" | "mail.wake_held")
        })
        .filter_map(|event| event.payload["rlmJobs"].as_array())
        .chain(
            events
                .iter()
                .filter(|event| event.kind == "kernel.jobs_noticed")
                .filter_map(|event| event.payload["ids"].as_array()),
        )
        .flatten()
        .filter_map(|id| id.as_str())
        .collect();
    events
        .iter()
        .filter(|event| {
            event.kind == "kernel.job_finished"
                && event.payload["id"]
                    .as_str()
                    .is_some_and(|id| !seen.contains(id))
        })
        .collect()
}

impl Task {
    pub fn has_rlm_jobs(&self) -> bool {
        self.rlm.jobs.active()
    }
}
