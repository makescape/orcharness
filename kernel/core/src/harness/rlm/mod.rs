//! Background commands of the kernel (`kernel.jobs`). The task thread owns their journal
//! and lifecycle.
mod jobs;
pub(super) use jobs::shown_command;

use super::{Harness, HarnessError, Task};
use crate::flags::Flag;
use orcharness_kernel_store::journal::Event;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Runtime {
    pub(super) jobs: jobs::Jobs,
    pub(super) job_wait_noticed: bool,
}

impl Harness {
    fn jobs_flag(&self) -> bool {
        self.config.flags.on(Flag::KernelJobs)
    }

    /// `orcharness.run` is in the kernel: asked for, and a backend whose process-tree cleanup
    /// was validated.
    pub fn jobs_enabled(&self) -> bool {
        self.jobs_flag() && jobs::supported()
    }

    /// Checks whether a completed background command can wake this task under its current preferences.
    pub fn rlm_wake_pending(&self, task: &str) -> Result<bool, HarnessError> {
        if !self.jobs_flag() || !self.job_wake_allowed(task)? {
            return Ok(false);
        }
        Ok(!pending_jobs(&self.rlm_job_events(task)?, true).is_empty())
    }

    pub(super) fn rlm_job_prompt(&self, task: &str) -> Result<(Vec<String>, String), HarnessError> {
        if !self.jobs_flag() {
            return Ok(Default::default());
        }
        let events = self.rlm_job_events(task)?;
        let pending = pending_jobs(&events, false);
        if pending.is_empty() {
            return Ok(Default::default());
        }
        Ok(finished_note(
            pending,
            "[Orcharness background commands finished]\n",
        ))
    }

    fn rlm_job_events(&self, task: &str) -> Result<Vec<Event>, HarnessError> {
        Ok(self.journal().task_kinds(
            &[task],
            &[
                "turn.prompt_accepted",
                "turn.finished",
                "turn.started",
                "turn.failed",
                "turn.queued_by_user",
                "turn.redo_expired",
                "mail.wake",
                "mail.wake_held",
                "kernel.jobs_noticed",
                "host.result",
                "kernel.job_finished",
                "checkpoint.restored",
            ],
        )?)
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
        let events = self.rlm_job_events(task)?;
        let (ids, note) = finished_note(
            pending_jobs(&events, false),
            "[orcharness] Background commands finished:\n",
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
                .unwrap_or_default()
                + &stopped_by(&event.payload["limit"]);
            note.push_str(&format!("- {id}: {status}{exit}. "));
            if let Some(error) = event.payload["error"].as_str() {
                note.push_str(error);
                note.push(' ');
            }
            note.push_str(&format!(
                "To inspect retained output, use orcharness.job({id:?}).tail().\n"
            ));
        }
    }
    (ids, note)
}

/// Which kernel cap stopped a command, and its value (`limit` of `kernel.job_finished`).
fn stopped_by(limit: &serde_json::Value) -> String {
    let field = |name: &str| limit[name].as_u64().unwrap_or_default();
    match limit["kind"].as_str() {
        Some("cpu") => format!(
            " (stopped by its CPU time limit: {:.1} s of CPU time used, every process and core \
             counted, over the {:.1} s it may use)",
            field("usedMs") as f64 / 1000.0,
            field("limitMs") as f64 / 1000.0
        ),
        Some("memory") => format!(
            " (stopped by its memory limit: {} MiB held, over the {} MiB it may hold)",
            field("usedBytes").div_ceil(1024 * 1024),
            field("limitBytes").div_ceil(1024 * 1024)
        ),
        _ => String::new(),
    }
}

pub(super) fn pending_jobs(events: &[Event], automatic: bool) -> Vec<&Event> {
    let events = super::fresh::conversation(events);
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
        // A wait or a status read that returned the end: the cell already knows it.
        .chain(events.iter().filter_map(|event| {
            let summary = &event.payload["summary"];
            (event.kind == "host.result"
                && matches!(
                    event.payload["method"].as_str(),
                    Some("rlm.job_wait" | "rlm.job_status")
                )
                && summary["status"].as_str().is_some_and(|s| s != "running"))
            .then(|| summary["id"].as_str())
            .flatten()
        }))
        .collect();
    // The user stopped that turn: its commands do not start the agent again. The next
    // message tells their end.
    let stopped: HashSet<_> = events
        .iter()
        .filter(|event| {
            automatic && event.kind == "turn.failed" && event.payload["reason"] == "interrupted"
        })
        .filter_map(|event| event.turn)
        .collect();
    let edits = orcharness_kernel_store::turn_edits::TurnEdits::read(events);
    events
        .iter()
        .filter(|event| {
            event.kind == "kernel.job_finished"
                && edits.keeps(event)
                && !event.turn.is_some_and(|turn| stopped.contains(&turn))
                && event.payload["id"]
                    .as_str()
                    .is_some_and(|id| !seen.contains(id))
        })
        .collect()
}

impl Task {
    /// Whether any of the task's background jobs are still active.
    pub fn has_rlm_jobs(&self) -> bool {
        self.rlm.jobs.active()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn background_commands_from_reverted_turns_are_not_announced_or_woken() {
        let event = |seq, turn, kind: &str, payload| Event {
            seq,
            turn,
            ts_ms: seq,
            task_id: "desk-edited".into(),
            kind: kind.into(),
            payload,
        };
        let events = [
            event(1, Some(1), "kernel.job_finished", json!({"id":"1-1"})),
            event(2, Some(2), "kernel.job_finished", json!({"id":"2-1"})),
            event(
                3,
                None,
                "checkpoint.restored",
                json!({"turnEdit":{"turn":2,"reverted":true}}),
            ),
        ];
        for automatic in [false, true] {
            let notices = pending_jobs(&events, automatic);
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].payload["id"], "1-1");
        }
    }
}
