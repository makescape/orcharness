//! An engine started again in its session after its process ended (DEV-ESC-100): what
//! the journal says of it. The host decides when, within a
//! [`crate::engine_exit::RestartBudget`]; the window reads these events in the thread.
use super::{Harness, HarnessError};
use crate::engine_exit::{EngineExit, Restart, MAX_RESTARTS, RESTART_WINDOW};
use serde_json::json;

impl Harness {
    /// `task.engine_exited`: how the process of `engine` ended, during `turn` if it was
    /// in one. Its stderr is redacted already, and again by the journal.
    pub fn record_engine_exit(
        &self,
        task_id: &str,
        turn: Option<u32>,
        engine: &str,
        exit: &EngineExit,
    ) -> Result<(), HarnessError> {
        let mut payload = serde_json::to_value(exit).unwrap_or_else(|_| json!({}));
        payload["engine"] = json!(engine);
        self.record(task_id, turn, "task.engine_exited", payload)
            .map(drop)
    }

    /// What a new engine of `task_id` starts from: the turns of its journal.
    pub fn engine_restart_recap(&self, task_id: &str) -> Result<String, HarnessError> {
        let events = self.journal.task_events(task_id)?;
        Ok(super::restart_recap(&events))
    }

    /// `task.engine_restarted`: a new engine runs, which got `recap`, or none when it loaded
    /// its own session again (`resume: "native"`).
    pub fn record_engine_restart(
        &self,
        task_id: &str,
        engine: &str,
        restart: &Restart,
        recap: Option<&str>,
    ) -> Result<(), HarnessError> {
        let mut payload = serde_json::to_value(restart).unwrap_or_else(|_| json!({}));
        payload["engine"] = json!(engine);
        match recap {
            Some(recap) => {
                payload["resume"] = json!("recap");
                payload["recap"] = json!(recap);
            }
            None => payload["resume"] = json!("native"),
        }
        self.record(task_id, None, "task.engine_restarted", payload)
            .map(drop)
    }

    /// `task.engine_restart_failed`: the new engine of `restart` did not start.
    pub fn record_engine_restart_failure(
        &self,
        task_id: &str,
        engine: &str,
        restart: &Restart,
        error: &str,
    ) -> Result<(), HarnessError> {
        let mut payload = serde_json::to_value(restart).unwrap_or_else(|_| json!({}));
        payload["engine"] = json!(engine);
        payload["error"] = json!(error);
        self.record(task_id, None, "task.engine_restart_failed", payload)
            .map(drop)
    }

    /// `task.engine_restart_refused`: `recent` restarts in the window already.
    pub fn record_engine_restart_refusal(
        &self,
        task_id: &str,
        engine: &str,
        recent: usize,
    ) -> Result<(), HarnessError> {
        let payload = json!({
            "engine": engine, "recent": recent, "max": MAX_RESTARTS,
            "windowSecs": RESTART_WINDOW.as_secs(),
        });
        self.record(task_id, None, "task.engine_restart_refused", payload)
            .map(drop)
    }
}
