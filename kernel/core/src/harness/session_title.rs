//! Background titles run independently of the turn, on its own Claude login.

use super::{Harness, Task};
use crate::engine::SessionTitleRequest;
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

#[derive(Default)]
pub(super) struct SessionTitles {
    jobs: Mutex<HashMap<String, JoinHandle<()>>>,
    stopping: Arc<AtomicBool>,
}

impl Drop for SessionTitles {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
    }
}

impl Harness {
    pub(super) fn start_session_title(
        &self,
        task: &Task,
        (engine_id, engine): (&str, &str),
        mut started: Event,
        request: SessionTitleRequest,
    ) {
        let Value::String(prompt) = started.payload["consigne"].take() else {
            return;
        };
        if prompt.trim().is_empty() {
            return;
        }
        // A title is no reason to fail a turn: without its line in the log, none is asked for.
        #[cfg(unix)]
        if let Err(error) = self.audit_request(Some(&task.id), "title", engine_id) {
            return self.title_failed(&task.id, task.turn, &error.to_string());
        }
        #[cfg(not(unix))]
        let _ = engine_id;
        let id = task.id.clone();
        let engine = engine.to_owned();
        let turn = task.turn;
        let stop = Arc::clone(&task.turn_control.title_stop);
        let stopping = Arc::clone(&self.session_titles.stopping);
        let harness = Arc::downgrade(&self.0);
        let mut jobs = self
            .session_titles
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if stopping.load(Ordering::Acquire) {
            return;
        }
        jobs.retain(|_, job| !job.is_finished());
        if jobs.contains_key(&task.id) {
            return;
        }
        match thread::Builder::new()
            .name("session title".into())
            .spawn(move || {
                // Check before asking, and check again atomically with the write on return.
                {
                    let Some(harness) = harness.upgrade().map(Harness) else {
                        return;
                    };
                    match harness.journal.latest_task_kind(&id, "task.title_set") {
                        Ok(Some(_)) => return,
                        Ok(None) => {}
                        Err(_) => {
                            harness.title_failed(&id, turn, "Cannot check the session title");
                            return;
                        }
                    }
                }
                let cancelled = || stopping.load(Ordering::Acquire) || stop.load(Ordering::Acquire);
                let reply = request(prompt, &cancelled);
                let Some(harness) = harness.upgrade().map(Harness) else {
                    return;
                };
                let usage = reply.usage.map_or(Ok(()), |usage| {
                    harness
                        .record_title_usage(&id, turn, &engine, usage)
                        .map_err(|error| format!("Cannot save the title request's usage: {error}"))
                });
                let result = reply.title.and_then(|title| {
                    if cancelled() {
                        return Err("Title request stopped".into());
                    }
                    harness
                        .write_task_title(&id, &title, true)
                        .map_err(|error| format!("Cannot save the generated title: {error}"))
                });
                if let Err(error) = result.and(usage) {
                    harness.title_failed(&id, turn, &error);
                }
            }) {
            Ok(job) => {
                jobs.insert(task.id.clone(), job);
            }
            Err(_) => self.title_failed(&task.id, turn, "Cannot start title worker"),
        }
    }

    fn title_failed(&self, task: &str, turn: u32, error: &str) {
        let _ = self.record(
            task,
            Some(turn),
            "task.title_generation_failed",
            json!({"error": error}),
        );
    }

    pub(super) fn stop_session_title(&self, task: &Task) {
        task.turn_control.title_stop.store(true, Ordering::Release);
        let job = self
            .session_titles
            .jobs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&task.id);
        if let Some(job) = job {
            let _ = job.join();
        }
    }

    /// Stops and reaps outstanding title inference before the daemon exits.
    pub fn shutdown_session_titles(&self) {
        self.session_titles.stopping.store(true, Ordering::Release);
        let jobs = std::mem::take(
            &mut *self
                .session_titles
                .jobs
                .lock()
                .unwrap_or_else(|p| p.into_inner()),
        );
        for job in jobs.into_values() {
            let _ = job.join();
        }
    }
}
