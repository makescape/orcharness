//! Experimental REPL capabilities. The task thread owns their journal and lifecycle.
mod jobs;
pub(super) use jobs::shown_command;
mod state;
mod variables;
pub(super) use variables::restored_note;

use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use std::collections::HashSet;
use termorcharness_store::journal::Event;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) jobs: jobs::Jobs,
    pub(super) job_wait_noticed: bool,
    pub(super) state: state::State,
    /// In memory only: for a kernel that restarts within this session.
    pub(super) variables: variables::Variables,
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

    /// The namespace's JSON variables, kept in memory for a kernel that restarts.
    pub(super) fn rlm_variables_enabled(&self) -> bool {
        self.config.flags.on(Flag::KernelRlmVariables)
    }

    /// Background commands asked for: `kernel.jobs`, or `kernel.rlm` which includes them.
    fn jobs_flag(&self) -> bool {
        self.config.flags.on(Flag::KernelJobs) || self.rlm_enabled()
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

pub(super) fn unknown_query_usage(events: &[termorcharness_store::journal::Event]) -> bool {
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
