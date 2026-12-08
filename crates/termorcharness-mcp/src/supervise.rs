//! Supervision of the stdio servers: a server that stops (crash, broken
//! stream, no answer in time) is started again on its next use, at most
//! [`MAX_RESTARTS`] times over the task, then disabled for the rest of it.
//! Every restart and the disabling are events for the journal.
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::time::Duration;

/// Restarts of one stdio server over a task, after its first start.
pub const MAX_RESTARTS: u32 = 5;

/// Something the harness journals for the task: `mcp.restarted`, `mcp.disabled`.
#[derive(Debug, Clone, PartialEq)]
pub struct HubEvent {
    pub kind: &'static str,
    pub payload: Value,
}

#[derive(Default)]
struct State {
    /// Processes started so far.
    launches: u32,
    last_failure: Option<String>,
    disabled: Option<String>,
    /// Its last process was stopped by the caller, not by a failure: the next
    /// start replaces it without waiting and is no restart.
    interrupted: bool,
}

#[derive(Default)]
pub(crate) struct Supervisor {
    states: BTreeMap<String, State>,
    events: Vec<HubEvent>,
}

impl Supervisor {
    /// Before starting `server`'s process: refused once disabled; after a
    /// failure, waits a little longer each time (0.1 s, 0.2 s…).
    pub(crate) fn before_launch(&mut self, server: &str) -> Result<(), String> {
        let state = self.states.entry(server.into()).or_default();
        if let Some(reason) = &state.disabled {
            return Err(format!(
                "MCP server {server} is disabled for this task after {MAX_RESTARTS} restarts (last failure: {reason})"
            ));
        }
        if state.launches > 0 && !state.interrupted {
            std::thread::sleep(Duration::from_millis(100 * u64::from(state.launches)));
        }
        Ok(())
    }

    /// The process is running: a start after the first is a restart, journaled,
    /// unless it replaces one the caller stopped ([`Supervisor::interrupted`]).
    pub(crate) fn launched(&mut self, server: &str) {
        let state = self.states.entry(server.into()).or_default();
        if std::mem::take(&mut state.interrupted) {
            return;
        }
        if state.launches > 0 {
            self.events.push(HubEvent {
                kind: "mcp.restarted",
                payload: json!({
                    "server": server, "restart": state.launches,
                    "maxRestarts": MAX_RESTARTS, "reason": state.last_failure,
                }),
            });
        }
        state.launches += 1;
    }

    /// The process stopped or broke its stream. `Err` once it has used up its
    /// restarts: it is disabled, and the error says so.
    pub(crate) fn failed(&mut self, server: &str, reason: &str) -> Result<(), String> {
        let state = self.states.entry(server.into()).or_default();
        state.last_failure = Some(reason.into());
        if state.launches <= MAX_RESTARTS {
            return Ok(());
        }
        state.disabled = Some(reason.into());
        self.events.push(HubEvent {
            kind: "mcp.disabled",
            payload: json!({ "server": server, "restarts": MAX_RESTARTS, "reason": reason }),
        });
        Err(format!(
            "MCP server {server}: {reason}; disabled for this task after {MAX_RESTARTS} restarts"
        ))
    }

    /// The caller stopped a wait on `server` and its process goes: no failure, and
    /// the next start is no restart.
    pub(crate) fn interrupted(&mut self, server: &str) {
        self.states.entry(server.into()).or_default().interrupted = true;
    }

    pub(crate) fn take_events(&mut self) -> Vec<HubEvent> {
        std::mem::take(&mut self.events)
    }
}
