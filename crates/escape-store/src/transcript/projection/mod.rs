//! Journal events → transcript entries. Pure: the same events always give
//! the same entries, which is what lets `journal check` compare a file with
//! the journal.
//!
//! - [`harness`]: escape's loop (consigne, messages, `run_code`), stateful
//! - [`engines`]: what the engines report about themselves, stateless
mod emit;
mod engines;
mod harness;

use crate::journal::Event;
use crate::transcript::model::Entry;
use emit::Emit;

/// Turns journal events into transcript entries, one task at a time.
#[derive(Debug, Default)]
pub struct Projector {
    turn: harness::Turn,
}

impl Projector {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn project(&mut self, event: &Event) -> Vec<Entry> {
        let emit = Emit { event };
        self.turn
            .project(&emit)
            .unwrap_or_else(|| engines::project(&emit))
    }
}

/// Entries of a whole task, from its journal events in `seq` order.
pub fn project(events: &[Event]) -> Vec<Entry> {
    let mut projector = Projector::new();
    events.iter().flat_map(|e| projector.project(e)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;
    use crate::transcript::model::{Block, Role};
    use crate::transcript::FORMAT;
    use serde_json::json;
    use std::path::Path;

    fn journal(dir: &Path) -> Journal {
        Journal::open(dir.join("journal.sqlite3")).unwrap()
    }

    fn turn(journal: &Journal, task: &str) {
        let add = |turn, kind: &str, payload| {
            journal.append(task, turn, kind, payload).unwrap();
        };
        add(None, "task.created", json!({ "base": "HEAD" }));
        add(
            Some(1),
            "turn.started",
            json!({ "consigne": "Compte les lignes" }),
        );
        add(Some(1), "engine.message", json!({ "text": "Je regarde." }));
        add(
            Some(1),
            "tool.requested",
            json!({ "toolId": "c1", "name": "run_code", "input": { "code": "print(2)" } }),
        );
        add(
            Some(1),
            "permission.decided",
            json!({ "by": "policy", "decision": { "decision": "allow" } }),
        );
        add(
            Some(1),
            "kernel.exec",
            json!({ "toolId": "c1", "code": "print(2)" }),
        );
        add(
            Some(1),
            "kernel.output",
            json!({ "toolId": "c1", "stream": "stdout", "text": "2\n" }),
        );
        add(
            Some(1),
            "permission.decided",
            json!({ "by": "policy", "decision": { "decision": "deny", "reason": "host call refused" } }),
        );
        add(
            Some(1),
            "kernel.result",
            json!({ "toolId": "c1", "outcome": { "status": "ok", "durationMs": 3 } }),
        );
        add(
            Some(1),
            "tool.requested",
            json!({ "toolId": "c2", "name": "run_code", "input": { "code": "x" } }),
        );
        add(
            Some(1),
            "permission.decided",
            json!({ "by": "human", "decision": { "decision": "deny", "reason": "non" } }),
        );
        add(
            Some(1),
            "tool.denied",
            json!({ "toolId": "c2", "reason": "non" }),
        );
        add(
            Some(1),
            "tool.requested",
            json!({ "toolId": "c3", "name": "run_code", "input": { "code": "y" } }),
        );
        add(
            Some(1),
            "engine.codex.usage",
            json!({ "tokenUsage": { "total": { "totalTokens": 9 } } }),
        );
        add(Some(1), "turn.failed", json!({ "error": "boom" }));
        add(None, "task.closed", json!({}));
    }

    #[test]
    fn an_interrupted_turn_closes_its_cells_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |turn, kind: &str, payload| {
            journal.append("t2", turn, kind, payload).unwrap();
        };
        add(Some(1), "turn.started", json!({ "consigne": "a" }));
        add(
            Some(1),
            "tool.requested",
            json!({ "toolId": "c1", "name": "run_code", "input": { "code": "x" } }),
        );
        add(Some(1), "turn.interrupted", json!({ "reason": "stopped" }));
        add(None, "task.reopened", json!({ "turns": 1 }));
        add(
            None,
            "task.mode_changed",
            json!({ "from": "ask", "to": "full", "kernelRestarted": true }),
        );
        let entries = project(&journal.task_events("t2").unwrap());
        let tail: Vec<&Block> = entries
            .iter()
            .rev()
            .take(4)
            .map(|e| &e.content[0])
            .collect();
        assert!(
            matches!(tail[0], Block::Notice { kind, text } if kind == "task.mode_changed"
            && text == "permission mode: full, kernel restarted")
        );
        assert!(matches!(tail[1], Block::Notice { kind, .. } if kind == "task.reopened"));
        assert!(matches!(tail[2], Block::Notice { kind, .. } if kind == "turn.interrupted"));
        assert!(matches!(tail[3], Block::ToolResult { status, .. } if status == "no_result"));
    }

    #[test]
    fn mail_wakes_and_holds_are_neutral_notices_without_an_empty_user_message() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append("c", None, "mail.wake", json!({"ids":["f-w-1"]}))
            .unwrap();
        journal
            .append(
                "c",
                Some(1),
                "turn.started",
                json!({"consigne":"", "mail":["f-w-1"]}),
            )
            .unwrap();
        journal
            .append("c", None, "mail.wake_held", json!({"ids":["f-w-2"]}))
            .unwrap();
        let entries = project(&journal.task_events("c").unwrap());
        assert_eq!(entries.len(), 2);
        assert!(matches!(&entries[0].content[0], Block::Notice {kind, ..} if kind == "mail.wake"));
        assert!(
            matches!(&entries[1].content[0], Block::Notice {kind, ..} if kind == "mail.wake_held")
        );
    }

    #[test]
    fn the_workers_of_a_task_are_notices_of_its_thread() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |turn, kind: &str, payload| {
            journal.append("t3", turn, kind, payload).unwrap();
        };
        add(
            Some(1),
            "worker.spawned",
            json!({ "task": "t3-w1", "title": "Tests", "engine": "codex", "prompt": "p" }),
        );
        add(
            None,
            "worker.stopped",
            json!({ "task": "t3-w1", "title": "Tests", "reason": "x" }),
        );
        let entries = project(&journal.task_events("t3").unwrap());
        let texts: Vec<(&str, &str)> = entries
            .iter()
            .map(|e| match &e.content[0] {
                Block::Notice { kind, text } => (kind.as_str(), text.as_str()),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(
            texts,
            [
                ("worker.spawned", "codex · Tests · t3-w1"),
                ("worker.stopped", "Tests · t3-w1")
            ]
        );
    }

    /// DEV-ESC-45: a turn without a place says so in its thread, then when it gets one.
    #[test]
    fn a_turn_in_line_for_a_place_is_a_notice_of_its_thread() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t4", Some(1), kind, payload).unwrap();
        };
        add("turn.started", json!({ "consigne": "a" }));
        add(
            "turn.queued",
            json!({ "engine": "codex", "limit": 2, "running": 2 }),
        );
        add("turn.placed", json!({ "engine": "codex", "limit": 2 }));
        let entries = project(&journal.task_events("t4").unwrap());
        let notices: Vec<(&str, &str)> = entries
            .iter()
            .filter_map(|e| match &e.content[0] {
                Block::Notice { kind, text } => Some((kind.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [("turn.queued", "codex 2/2"), ("turn.placed", "codex")]
        );
    }

    /// DEV-ESC-100: an engine that ended, its restart, a failed one and a refused one.
    #[test]
    fn the_end_of_an_engine_and_its_restarts_are_notices_of_the_thread() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("t5", None, kind, payload).unwrap();
        };
        add(
            "task.engine_exited",
            json!({ "engine": "codex", "code": 3, "reason": "fin de flux",
                    "stderr": "starting\npanic: sk-ant-api03-abcdefghijklmnopqrstuvwxyz" }),
        );
        add(
            "task.engine_restarted",
            json!({ "engine": "codex", "number": 1, "recent": 1, "max": 3, "windowSecs": 300,
                    "resume": "recap", "recap": "…" }),
        );
        add(
            "task.engine_exited",
            json!({ "engine": "claude", "reason": "budget spent", "cap": true }),
        );
        add(
            "task.engine_restart_failed",
            json!({ "engine": "codex", "error": "agent ACP arrêté : fin de flux" }),
        );
        add(
            "task.engine_restart_refused",
            json!({ "engine": "codex", "recent": 3, "max": 3, "windowSecs": 300 }),
        );
        let entries = project(&journal.task_events("t5").unwrap());
        let notices: Vec<(&str, &str)> = entries
            .iter()
            .filter_map(|e| match &e.content[0] {
                Block::Notice { kind, text } => Some((kind.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            notices,
            [
                (
                    "task.engine_exited",
                    "codex · code 3 · fin de flux · panic: [secret expurgé]"
                ),
                ("task.engine_restarted", "codex 1/3 5"),
                ("task.engine_exited", "claude · cap · budget spent"),
                (
                    "task.engine_restart_failed",
                    "codex · agent ACP arrêté : fin de flux"
                ),
                ("task.engine_restart_refused", "codex 3/3 5"),
            ]
        );
    }

    /// DEV-ESC-81: a restore names what came back and its backup, a fork its two ends.
    #[test]
    fn restores_and_forks_are_notices_of_both_threads() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |task: &str, kind: &str, payload| {
            journal.append(task, None, kind, payload).unwrap();
        };
        add(
            "t4",
            "checkpoint.restored",
            json!({ "target": "aaaa", "turn": 2, "backup": "bbbb1111", "commit": "cccc",
                    "files": [{ "path": "a" }, { "path": "b" }], "changes": [] }),
        );
        add(
            "t4",
            "checkpoint.restored",
            json!({ "target": "bbbb1111", "turn": null, "backup": "dddd", "files": [] }),
        );
        add(
            "t4",
            "checkpoint.restore_failed",
            json!({ "target": "aaaa", "backup": "eeee", "error": "dossier changé" }),
        );
        add(
            "t4",
            "task.forked",
            json!({ "to": "t5", "checkpoint": "aaaa", "turn": 0 }),
        );
        add(
            "t5",
            "task.created",
            json!({ "forkedFrom": { "task": "t4", "checkpoint": "aaaa", "turn": 2, "recap": "r" },
                    "rules": { "truncated": true, "files": [], "limit": 10 } }),
        );
        let notices = |task: &str| -> Vec<(String, String)> {
            project(&journal.task_events(task).unwrap())
                .into_iter()
                .map(|e| match &e.content[0] {
                    Block::Notice { kind, text } => (kind.clone(), text.clone()),
                    other => panic!("{other:?}"),
                })
                .collect()
        };
        let pair = |kind: &str, text: &str| (kind.to_owned(), text.to_owned());
        assert_eq!(
            notices("t4"),
            [
                pair(
                    "checkpoint.restored",
                    "restored to turn 2 · 2 file(s) · backup bbbb1111"
                ),
                pair(
                    "checkpoint.restored",
                    "restored to checkpoint bbbb1111 · 0 file(s) · backup dddd"
                ),
                pair("checkpoint.restore_failed", "dossier changé"),
                pair("task.forked", "forked to t5 at the start of the task"),
            ]
        );
        assert_eq!(
            notices("t5"),
            [
                pair("task.created", "project rules: none (cut at 10 bytes)"),
                pair("task.forked_from", "forked from t4 at turn 2"),
            ]
        );
    }

    #[test]
    fn a_turn_reads_as_a_conversation() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        turn(&journal, "t1");
        let entries = project(&journal.task_events("t1").unwrap());
        let shape: Vec<(Role, &str)> = entries
            .iter()
            .map(|e| {
                let kind = match &e.content[0] {
                    Block::Text { .. } => "text",
                    Block::Reasoning { .. } => "reasoning",
                    Block::ToolUse { .. } => "tool_use",
                    Block::ToolResult { status, .. } => status.as_str(),
                    Block::Notice { kind, .. } => kind.as_str(),
                    Block::Agent { step, .. } => step.as_str(),
                };
                (e.role, kind)
            })
            .collect();
        assert_eq!(
            shape,
            [
                (Role::User, "text"),
                (Role::Assistant, "text"),
                (Role::Assistant, "tool_use"),
                // The host call refused inside the cell does not answer c1.
                (Role::Tool, "ok"),
                (Role::Assistant, "tool_use"),
                // Answered once, by the refusal; tool.denied adds nothing.
                (Role::Tool, "denied"),
                (Role::Assistant, "tool_use"),
                (Role::Tool, "no_result"),
                (Role::System, "turn.failed"),
                (Role::System, "task.closed"),
            ]
        );
        assert_eq!(
            entries[3].content[0],
            Block::ToolResult {
                tool_use_id: "c1".into(),
                status: "ok".into(),
                output: "2\n".into(),
                error: None,
                images: Vec::new(),
            }
        );
        assert!(entries.iter().all(|e| e.v == FORMAT && e.seq > 0));
    }
}
