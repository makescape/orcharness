//! Experimental REPL capabilities. The task thread owns their journal and lifecycle.
mod jobs;
mod state;

use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use escape_store::journal::Event;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) jobs: jobs::Jobs,
    pub(super) state: state::State,
    pub(super) query_turn: u32,
    pub(super) query_count: u32,
    pub(super) query_unmeasured: bool,
}

impl Harness {
    pub fn rlm_enabled(&self) -> bool {
        self.config.flags.on(Flag::KernelRlm)
    }

    pub(super) fn rlm_state_enabled(&self) -> bool {
        self.config.flags.on(Flag::KernelRlmState)
    }

    pub(super) fn rlm_jobs_enabled(&self) -> bool {
        self.rlm_enabled() && jobs::supported()
    }

    pub fn rlm_wake_pending(&self, task: &str) -> Result<bool, HarnessError> {
        if !self.rlm_enabled() || !self.wake_allowed(task)? {
            return Ok(false);
        }
        Ok(!pending_jobs(&self.journal().task_events(task)?, true).is_empty())
    }

    pub(super) fn rlm_job_prompt(&self, task: &str) -> Result<(Vec<String>, String), HarnessError> {
        if !self.rlm_enabled() {
            return Ok(Default::default());
        }
        let events = self.journal().task_events(task)?;
        let pending = pending_jobs(&events, false);
        if pending.is_empty() {
            return Ok(Default::default());
        }
        let mut ids = Vec::new();
        let mut note = String::from("[Escape background jobs completed]\n");
        for event in pending.into_iter().take(32) {
            if let (Some(id), Some(status)) = (
                event.payload["id"].as_str(),
                event.payload["status"].as_str(),
            ) {
                ids.push(id.to_owned());
                note.push_str(&format!("- {id}: {status}. To inspect retained output, use escape.job({id:?}).tail().\n"));
            }
        }
        Ok((ids, note))
    }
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

pub(super) fn unknown_query_usage(events: &[escape_store::journal::Event]) -> bool {
    let measured: std::collections::HashSet<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.query_finished" && event.payload["measured"] == true)
        .filter_map(|event| Some((event.turn?, event.payload["id"].as_str()?)))
        .collect();
    events
        .iter()
        .filter(|event| event.kind == "kernel.query_started")
        .any(|event| {
            event
                .turn
                .zip(event.payload["id"].as_str())
                .is_none_or(|key| !measured.contains(&key))
        })
}
