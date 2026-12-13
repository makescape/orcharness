//! What worked and what failed over a window, in numbers: the question the
//! back office answers first. `check` says what a correct run never does; this
//! says how runs ended, sub-agents included, and why the last ones failed.
use orcharness_kernel_store::journal::Event;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// Latest failures kept in a report.
const MAX_FAILURES: usize = 100;

/// Success and failure counts for completed work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Count {
    /// Completed items with a successful outcome.
    pub ok: u32,
    /// Completed items with a failed outcome.
    pub failed: u32,
}

impl Count {
    fn add(&mut self, ok: bool) {
        if ok {
            self.ok += 1;
        } else {
            self.failed += 1;
        }
    }
}

/// One recent failure selected from the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    /// Sequence number of the source event.
    pub seq: i64,
    /// Timestamp of the failure in Unix milliseconds.
    pub ts_ms: i64,
    /// Task associated with the failure.
    pub task_id: String,
    /// Turn associated with the failure, if any.
    pub turn: Option<u32>,
    /// Journal event kind that reported the failure.
    pub kind: String,
    /// Display diagnostic extracted from the event payload.
    pub detail: String,
}

/// Aggregate operational outcomes and recent failure details from the journal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcomes {
    /// Distinct tasks represented in the selected events.
    pub tasks: usize,
    /// Successful and failed completed turns.
    pub turns: Count,
    /// Turns the app stopped before they ended: neither a success nor a failure.
    pub interrupted: u32,
    /// Successful and failed kernel cell executions.
    pub cells: Count,
    /// Successful and failed sub-agent runs.
    pub agents: Count,
    /// Sub-agents with a start and no end: still running, or cut by the app stopping.
    pub unfinished: u32,
    /// Recorded tool or permission refusals.
    pub denied: u32,
    /// Newest first.
    pub failures: Vec<Failure>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `events` in `seq` order, of any number of tasks.
pub fn outcomes(events: &[Event]) -> Outcomes {
    let mut report = Outcomes::default();
    let mut tasks = BTreeSet::new();
    let mut open = BTreeMap::new();
    for event in events {
        // Decisions taken outside a session (project trust) belong to no task.
        if !event.task_id.is_empty() {
            tasks.insert(event.task_id.as_str());
        }
        let p = &event.payload;
        let detail = match event.kind.as_str() {
            "turn.finished" => {
                report.turns.add(true);
                None
            }
            "turn.failed" => {
                report.turns.add(false);
                Some(text(p, "error").to_owned())
            }
            "turn.interrupted" => {
                report.interrupted += 1;
                None
            }
            "kernel.result" => {
                let outcome = &p["outcome"];
                let status = text(outcome, "status");
                report.cells.add(status == "ok");
                (status != "ok").then(|| format!("{status}: {}", text(outcome, "error")))
            }
            "agent.started" => {
                open.insert(text(p, "agentId").to_owned(), event);
                None
            }
            "agent.finished" => {
                open.remove(text(p, "agentId"));
                let ok = p["ok"] == true;
                report.agents.add(ok);
                (!ok).then(|| {
                    format!(
                        "{} · {}: {}",
                        text(p, "engine"),
                        text(p, "title"),
                        text(p, "text")
                    )
                })
            }
            "tool.denied" => {
                report.denied += 1;
                None
            }
            _ => None,
        };
        if let Some(detail) = detail {
            report.failures.push(Failure {
                seq: event.seq,
                ts_ms: event.ts_ms,
                task_id: event.task_id.clone(),
                turn: event.turn,
                kind: event.kind.clone(),
                detail,
            });
        }
    }
    report.tasks = tasks.len();
    report.unfinished = open.len() as u32;
    for event in open.into_values() {
        let p = &event.payload;
        report.failures.push(Failure {
            seq: event.seq,
            ts_ms: event.ts_ms,
            task_id: event.task_id.clone(),
            turn: event.turn,
            kind: "agent.unfinished".into(),
            detail: format!(
                "{} · {}: no end in the journal, still running or cut by the app stopping",
                text(p, "engine"),
                text(p, "title")
            ),
        });
    }
    report.failures.sort_by_key(|failure| failure.seq);
    report.failures.reverse();
    report.failures.truncate(MAX_FAILURES);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: i64, task: &str, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: task.into(),
            turn: Some(1),
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn each_ending_is_counted_and_failures_say_why_newest_first() {
        let report = outcomes(&[
            event(1, "a", "turn.finished", json!({})),
            event(
                2,
                "a",
                "kernel.result",
                json!({ "outcome": { "status": "ok" } }),
            ),
            event(
                3,
                "a",
                "kernel.result",
                json!({ "outcome": { "status": "error", "error": "boom" } }),
            ),
            event(
                4,
                "b",
                "agent.finished",
                json!({ "ok": true, "engine": "claude", "title": "Audit" }),
            ),
            event(
                5,
                "b",
                "agent.finished",
                json!({ "ok": false, "engine": "codex", "title": "Review", "text": "app-server stopped" }),
            ),
            event(6, "b", "turn.failed", json!({ "error": "engine" })),
            event(7, "b", "turn.interrupted", json!({})),
            event(8, "b", "tool.denied", json!({})),
            event(
                9,
                "b",
                "agent.started",
                json!({ "agentId": "a", "engine": "claude", "title": "Audit" }),
            ),
            event(
                10,
                "b",
                "agent.started",
                json!({ "agentId": "b", "engine": "claude", "title": "Follow-up" }),
            ),
            event(
                11,
                "b",
                "agent.finished",
                json!({ "agentId": "b", "ok": true }),
            ),
        ]);
        assert_eq!(report.tasks, 2);
        assert_eq!(report.turns, Count { ok: 1, failed: 1 });
        assert_eq!(report.cells, Count { ok: 1, failed: 1 });
        assert_eq!(report.agents, Count { ok: 2, failed: 1 });
        assert_eq!(report.unfinished, 1);
        assert_eq!(report.failures[0].kind, "agent.unfinished");
        assert!(report.failures[0].detail.starts_with("claude · Audit"));
        assert_eq!((report.interrupted, report.denied), (1, 1));
        let details: Vec<&str> = report.failures[1..]
            .iter()
            .map(|f| f.detail.as_str())
            .collect();
        assert_eq!(
            details,
            [
                "engine",
                "codex · Review: app-server stopped",
                "error: boom"
            ]
        );
    }
}
