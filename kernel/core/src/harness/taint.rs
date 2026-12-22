//! The contamination of a task ([`crate::taint`]): what made it tainted, kept
//! for its whole life, reopening and change of engine included. Each new
//! source is journaled (`task.tainted`) before it counts. Mail restores its recorded
//! provenance in the recipient turn thread before the engine receives the prompt.
use super::{Harness, HarnessError};
use crate::taint::{TaintSource, MAX_SOURCES};
use orcharness_kernel_store::journal::Event;
use serde_json::json;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Taint {
    sources: Vec<TaintSource>,
}

impl Taint {
    pub fn sources(&self) -> &[TaintSource] {
        &self.sources
    }

    /// `false` when it was known, or when the list is full: the task stays
    /// tainted by the sources it has.
    fn add(&mut self, source: &TaintSource) -> bool {
        if self.sources.len() >= MAX_SOURCES || self.sources.contains(source) {
            return false;
        }
        self.sources.push(source.clone());
        true
    }

    /// From the journal of a task being reopened.
    pub fn journaled(events: &[Event]) -> Self {
        let mut taint = Self::default();
        for event in events.iter().filter(|e| e.kind == "task.tainted") {
            if let Ok(source) = serde_json::from_value(event.payload["source"].clone()) {
                taint.add(&source);
            }
        }
        taint
    }
}

impl Harness {
    /// Adds `source` to `taint`. A new one is journaled; it counts even when the
    /// journal fails, since a card too many is the safe side.
    pub(super) fn taint(
        &self,
        task_id: &str,
        turn: u32,
        taint: &mut Taint,
        source: TaintSource,
        tool_id: &str,
    ) -> Result<(), HarnessError> {
        if !taint.add(&source) {
            return Ok(());
        }
        let recorded = self
            .record(
                task_id,
                Some(turn),
                "task.tainted",
                json!({ "source": source, "toolId": tool_id }),
            )
            .map(drop);
        // What was let out before this secret stays shut from now on.
        self.tunnels_tainted(task_id);
        recorded
    }

    /// The same for a task that has not run a turn yet: a worker started by a
    /// tainted coordinator is tainted from its creation.
    #[cfg(feature = "orchestration")]
    pub(super) fn taint_from_start(
        &self,
        task: &mut super::Task,
        source: TaintSource,
    ) -> Result<(), HarnessError> {
        if !task.taint.add(&source) {
            return Ok(());
        }
        self.record(&task.id, None, "task.tainted", json!({ "source": source }))
            .map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn event(seq: i64, turn: Option<u32>, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "t".into(),
            turn,
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn a_reopened_task_keeps_every_source_once() {
        let env = json!({ "kind": "file", "path": ".env" });
        let events = [
            event(1, Some(1), "task.tainted", json!({ "source": env })),
            event(2, Some(2), "task.tainted", json!({ "source": env })),
            event(
                3,
                Some(2),
                "task.tainted",
                json!({ "source": { "kind": "redacted", "at": "cell" } }),
            ),
            event(
                4,
                Some(2),
                "task.tainted",
                json!({ "source": "unreadable" }),
            ),
        ];
        let taint = Taint::journaled(&events);
        assert_eq!(
            taint.sources(),
            [
                TaintSource::File {
                    path: ".env".into()
                },
                TaintSource::redacted("cell", None)
            ]
        );
        assert!(Taint::journaled(&[]).sources().is_empty());
    }
}
