//! Journal events → transcript entries. Pure: the same events always give
//! the same entries, which is what lets `journal check` compare a file with
//! the journal.
//!
//! - [`harness`]: orcharness's loop (consigne, messages, `run_code`), stateful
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
    /// Creates an empty projector for a single task's ordered event stream.
    pub fn new() -> Self {
        Self::default()
    }

    /// Feeds the next event and emits any completed transcript entries.
    pub fn project(&mut self, event: &Event) -> Vec<Entry> {
        let emit = Emit { event };
        self.turn
            .project(&emit)
            .unwrap_or_else(|| engines::project(&emit))
    }
}

/// The line of the thread for what became of a hook (`task.hook_context`, `extension.hooks`), none
/// when there is nothing to say: another harness tells it in its own thread, in the same words.
pub fn hook_notice(kind: &str, payload: &serde_json::Value) -> Option<String> {
    match kind {
        "task.hook_context" => harness::hook_failure(payload),
        "extension.hooks" => Some(harness::lapsed_hooks(payload)),
        _ => None,
    }
}

/// Entries of a whole task, from its journal events in `seq` order.
pub fn project(events: &[Event]) -> Vec<Entry> {
    let mut projector = Projector::new();
    let edits = crate::turn_edits::TurnEdits::read(events);
    events
        .iter()
        .filter(|event| edits.keeps(event))
        .flat_map(|event| projector.project(event))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;
    use crate::transcript::model::{Block, Role};
    use crate::transcript::FORMAT;
    use serde_json::{json, Value};
    use std::path::Path;

    fn journal(dir: &Path) -> Journal {
        Journal::open(dir.join("journal.sqlite3")).unwrap()
    }

    const CUT_NOTICE: &str = "Answer cut: the model reached its output limit while \
        reasoning, without running anything. Trying again.";
    const REPEATED_CUT_NOTICE: &str =
        "Turn stopped: the model reached its output limit again while \
        reasoning, without running anything. Split the request into smaller steps, or ask it to \
        start by writing code.";

    fn reasoning_cut(turn: u32, error: &str) -> (u32, &'static str, Value) {
        (
            turn,
            "runtime.turn_continued",
            json!({"cause": "output_cut", "error": error, "attempt": 1, "max": 1}),
        )
    }

    fn assert_notices(events: &[(u32, &str, Value)], expected: &[(&str, &str)]) {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        for (turn, kind, payload) in events {
            journal
                .append("t", Some(*turn), kind, payload.clone())
                .unwrap();
        }
        let entries = project(&journal.task_events("t").unwrap());
        let notices: Vec<_> = entries
            .iter()
            .flat_map(|entry| &entry.content)
            .filter_map(|block| match block {
                Block::Notice { kind, text } => Some((kind.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(notices, expected);
    }

    #[test]
    fn an_engine_stop_does_not_repeat_the_failed_turn_error() {
        assert_notices(
            &[
                (1, "turn.failed", json!({"error": "deadline"})),
                (
                    1,
                    "task.engine_exited",
                    json!({"engine": "claude", "code": null, "signal": null,
                           "reason": "deadline", "cap": true}),
                ),
            ],
            &[("turn.failed", "deadline")],
        );
    }

    #[test]
    fn two_reasoning_cuts_show_the_continuation_and_failure_notices_in_order() {
        assert_notices(
            &[
                reasoning_cut(1, "cut"),
                (1, "turn.failed", json!({"error": "cut"})),
                (
                    1,
                    "task.engine_exited",
                    json!({"engine": "claude", "reason": "cut", "cap": true}),
                ),
            ],
            &[
                ("runtime.turn_continued", CUT_NOTICE),
                ("turn.failed", REPEATED_CUT_NOTICE),
            ],
        );
    }

    #[test]
    fn other_engine_exits_keep_their_notices_after_a_failed_turn() {
        for (turn, exit, notice) in [
            (
                1,
                json!({"engine": "claude", "reason": "other"}),
                "claude · other",
            ),
            (
                1,
                json!({"engine": "claude", "reason": "deadline", "code": 0}),
                "claude · code 0 · deadline",
            ),
            (
                1,
                json!({"engine": "claude", "reason": "deadline", "signal": 9}),
                "claude · signal 9 · deadline",
            ),
            (
                2,
                json!({"engine": "claude", "reason": "deadline"}),
                "claude · deadline",
            ),
        ] {
            assert_notices(
                &[
                    (1, "turn.failed", json!({"error": "deadline"})),
                    (turn, "task.engine_exited", exit),
                ],
                &[("turn.failed", "deadline"), ("task.engine_exited", notice)],
            );
        }
    }

    #[test]
    fn a_new_turn_forgets_the_previous_failure() {
        assert_notices(
            &[
                (1, "turn.failed", json!({"error": "deadline"})),
                (2, "turn.started", json!({"consigne": "Continue"})),
                (
                    1,
                    "task.engine_exited",
                    json!({"engine": "claude", "reason": "deadline"}),
                ),
            ],
            &[
                ("turn.failed", "deadline"),
                ("task.engine_exited", "claude · deadline"),
            ],
        );
    }

    #[test]
    fn a_finished_turn_shows_only_the_continuation_notice() {
        assert_notices(
            &[reasoning_cut(1, "cut"), (1, "turn.finished", json!({}))],
            &[("runtime.turn_continued", CUT_NOTICE)],
        );
    }

    #[test]
    fn older_and_other_continuations_are_silent_in_the_thread() {
        assert_notices(
            &[
                (
                    1,
                    "runtime.turn_continued",
                    json!({"error": "cut", "attempt": 1, "max": 1}),
                ),
                (
                    1,
                    "runtime.turn_continued",
                    json!({"cause": "failure", "error": "cut"}),
                ),
                (
                    1,
                    "runtime.turn_continued",
                    json!({"cause": "other", "error": "cut"}),
                ),
                (
                    1,
                    "runtime.auxiliary_continued",
                    json!({"cause": "output_cut", "error": "cut"}),
                ),
                (1, "turn.failed", json!({"error": "cut"})),
            ],
            &[("turn.failed", "cut")],
        );
    }

    #[test]
    fn a_different_error_after_a_reasoning_cut_is_shown_as_written() {
        assert_notices(
            &[
                reasoning_cut(1, "cut"),
                (1, "turn.failed", json!({"error": "engine unavailable"})),
            ],
            &[
                ("runtime.turn_continued", CUT_NOTICE),
                ("turn.failed", "engine unavailable"),
            ],
        );
    }

    #[test]
    fn a_reasoning_cut_does_not_affect_the_next_turn() {
        assert_notices(
            &[
                reasoning_cut(1, "cut"),
                (1, "turn.interrupted", json!({})),
                (2, "turn.started", json!({"consigne": "Continue"})),
                (2, "turn.failed", json!({"error": "cut"})),
            ],
            &[
                ("runtime.turn_continued", CUT_NOTICE),
                (
                    "turn.interrupted",
                    "turn interrupted: orcharness stopped before it ended",
                ),
                ("turn.failed", "cut"),
            ],
        );
    }

    #[test]
    fn claude_shows_when_thinking_resumes() {
        assert_notices(
            &[
                (
                    1,
                    "engine.claude.thinking_resumable",
                    json!({"id": "msg1", "attempt": 1}),
                ),
                (
                    1,
                    "engine.claude.thinking_resumed",
                    json!({"id": "msg2", "parent": null}),
                ),
            ],
            &[(
                "engine.claude.thinking_resumed",
                "Reasoning resumed after a cut.",
            )],
        );
    }

    fn turn(journal: &Journal, task: &str) {
        let add = |turn, kind: &str, payload| {
            journal.append(task, turn, kind, payload).unwrap();
        };
        add(None, "task.created", json!({ "base": "HEAD" }));
        add(
            Some(1),
            "turn.started",
            json!({ "consigne": "Count the lines" }),
        );
        add(Some(1), "engine.message", json!({ "text": "Looking." }));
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
        // A background command's connection, refused meanwhile: not the tool's answer.
        add(
            Some(1),
            "permission.decided",
            json!({ "by": "human", "connection": "docs.example", "decision": { "decision": "deny", "reason": "not this host" } }),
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
    fn runtime_context_does_not_replace_the_transcript_result() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let append = |kind, payload| {
            journal.append("runtime", Some(1), kind, payload).unwrap();
        };
        for (id, status, output) in [
            ("sleep", "ok", ""),
            ("search", "ok", "matches\n"),
            ("cut", "interrupted", "partial"),
            ("broken", "error", ""),
        ] {
            append("tool.requested", json!({"toolId":id, "name":"run_code"}));
            append("kernel.output", json!({"toolId":id, "text":output}));
            let error = (status == "error").then_some("failure");
            append(
                "kernel.result",
                json!({"toolId":id, "outcome":{"status":status,"error":error}}),
            );
            append(
                "tool.result",
                json!({"toolId":id, "output":{"stdout":output,"status":status}}),
            );
        }
        append(
            "tool.requested",
            json!({"toolId":"worker","name":"spawn_task"}),
        );
        append(
            "tool.result",
            json!({"toolId":"worker","status":"ok","output":"started"}),
        );
        append(
            "tool.result",
            json!({"toolId":"worker","output":{"status":"ok","stdout":"started"}}),
        );
        append("tool.requested", json!({"toolId":"report","name":"report"}));
        append(
            "mission.worker_report",
            json!({"toolId":"report","report":{"outcome":"blocked"}}),
        );
        append(
            "tool.result",
            json!({"toolId":"report","output":{"status":"recorded"}}),
        );
        append("turn.finished", json!({}));
        let events = journal.task_events("runtime").unwrap();
        let entries = project(&events);
        let results: Vec<_> = entries
            .iter()
            .flat_map(|e| &e.content)
            .filter_map(|block| {
                if let Block::ToolResult {
                    tool_use_id,
                    status,
                    output,
                    error,
                    ..
                } = block
                {
                    Some((
                        tool_use_id.as_str(),
                        status.as_str(),
                        output.as_str(),
                        error.as_deref(),
                    ))
                } else {
                    None
                }
            })
            .collect();
        assert_eq!(
            results,
            [
                ("sleep", "ok", "", None),
                ("search", "ok", "matches\n", None),
                ("cut", "interrupted", "partial", None),
                ("broken", "error", "", Some("failure")),
                ("worker", "ok", "started", None),
                ("report", "ok", "", None),
            ]
        );
        let mut live = Projector::new();
        let streamed: Vec<_> = events.iter().flat_map(|e| live.project(e)).collect();
        assert_eq!(streamed, entries);
    }

    #[test]
    fn a_mission_budget_warning_is_visible_only_on_its_crossing() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let warning = json!({"committed":{"tokens":80}, "limit":{"tokens":100}});
        for payload in [
            json!({"warned":false}),
            json!({"warned":true, "budgetWarning":warning}),
            json!({"warned":true}),
        ] {
            journal
                .append("mission", None, "mission.execution", payload)
                .unwrap();
        }
        let entries = project(&journal.task_events("mission").unwrap());
        assert_eq!(entries.len(), 1);
        assert!(matches!(&entries[0].content[0],Block::Notice{kind,text}
            if kind=="mission.execution" && text.contains("80%") && text.contains("reservations")));
    }

    #[test]
    fn a_cache_miss_is_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t8",
                Some(2),
                "cache.miss",
                json!({ "missedTokens": 31_000, "promptTokens": 32_000, "cachedTokens": 0,
                    "model": null, "modelChanged": false, "idleMs": 1000, "reason": "prefix_changed" }),
            )
            .unwrap();
        let entries = project(&journal.task_events("t8").unwrap());
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "cache.miss".into(),
                text: "Prompt cache reuse decreased by 31\u{202f}000 tokens".into()
            }
        );
    }

    #[test]
    fn an_interrupted_steering_notice_identifies_the_message_without_sending_it_again() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t8",
                Some(2),
                "turn.steered",
                json!({"text":"Check the schema","pendingConfirmation":true}),
            )
            .unwrap();
        journal
            .append(
                "t8",
                Some(2),
                "turn.steer_unconfirmed",
                json!({"messageSeq":1,"preview":"Check the schema"}),
            )
            .unwrap();
        let entries = project(&journal.task_events("t8").unwrap());
        assert_eq!(entries.len(), 2);
        assert!(
            matches!(&entries[1].content[0], Block::Notice {kind,text} if kind=="turn.steer_unconfirmed" && text.contains("Check the schema") && text.contains("not be resent"))
        );
    }

    #[test]
    fn a_model_change_preview_is_a_notice_before_the_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t8",
                None,
                "cache.model_change",
                json!({"engine": "claude", "fromModel": "m1", "toModel": "m2", "estimatedUncachedTokens": 3100}),
            )
            .unwrap();
        let entries = project(&journal.task_events("t8").unwrap());
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "cache.model_change".into(),
                text:
                    "Changing model to m2 may resend about 3\u{202f}100 tokens without the cache."
                        .into(),
            }
        );
    }

    #[test]
    fn a_quota_wait_decision_is_a_notice() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        journal
            .append(
                "t9",
                None,
                "task.quota_wait",
                json!({ "decision": "wait", "resetsAtMs": 1_800_000_000_000_i64, "wake": 0,
                    "maxWakes": 3, "reason": "quota spent: waiting until 14:05" }),
            )
            .unwrap();
        let entries = project(&journal.task_events("t9").unwrap());
        assert_eq!(
            entries[0].content[0],
            Block::Notice {
                kind: "task.quota_wait".into(),
                text: "quota wait decision=wait resets=1800000000000 wake=0/3 · quota spent: \
                    waiting until 14:05"
                    .into()
            }
        );
    }

    #[test]
    fn claude_code_s_notes_are_said_when_read_cut_left_out_or_changed() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let memory = |state: &str, truncated: bool, first: bool| {
            json!({ "state": state, "key": "-work-example-a", "lines": 240, "truncated": truncated,
                "limitLines": 200, "limitBytes": 25000, "reason": "link", "first": first })
        };
        let add = |payload: Value| {
            journal
                .append("m", Some(1), "task.native_memory", payload)
                .unwrap()
        };
        add(memory("read", true, true));
        add(memory("absent", false, false));
        add(memory("read", false, false));
        add(memory("skipped", false, false));
        // Absent from the start: nothing to say.
        add(memory("absent", false, true));
        add(memory("skipped", false, true));
        let notices: Vec<String> = project(&journal.task_events("m").unwrap())
            .into_iter()
            .flat_map(|e| e.content)
            .filter_map(|block| match block {
                Block::Notice { kind, text } if kind == "task.native_memory" => Some(text),
                _ => None,
            })
            .collect();
        let shared =
            "notes of the memory folder -work-example-a, which Claude Code shares between \
                      the paths of the same key";
        assert_eq!(
            notices,
            [
                format!(
                    "Claude Code native memory read for Claude (MEMORY.md, 240 lines, cut \
                     at 200 lines or 25000 bytes: Claude does not read the end): {shared} · \
                     unverified data, read-only."
                ),
                "Claude Code native memory removed · Claude no longer gets it.".to_owned(),
                format!(
                    "Claude Code native memory changed (MEMORY.md, 240 lines): {shared} · \
                     Claude gets the new version."
                ),
                "Claude Code native memory removed (link) · Claude no longer gets it.".to_owned(),
                "Claude Code native memory not read: link.".to_owned(),
            ]
        );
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
    fn a_background_command_that_failed_is_named_in_its_notice() {
        let dir = tempfile::tempdir().unwrap();
        let journal = journal(dir.path());
        let add = |kind: &str, payload| {
            journal.append("jobs", Some(1), kind, payload).unwrap();
        };
        add(
            "kernel.job_started",
            json!({ "id": "1-4", "command": "legacy test" }),
        );
        for (id, status, command) in [
            ("1-1", "succeeded", Some("bun install")),
            ("1-2", "failed", Some("bun test")),
            ("1-3", "timed_out", Some("bun run long…")),
            ("1-4", "failed", None),
        ] {
            let mut payload = json!({ "id": id, "status": status });
            if let Some(command) = command {
                payload["command"] = json!(command);
            }
            add("kernel.job_finished", payload);
        }
        let told: Vec<String> = project(&journal.task_events("jobs").unwrap())
            .iter()
            .filter_map(|entry| match &entry.content[0] {
                Block::Notice { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(told[0], "Command 1-1 finished (succeeded)");
        assert_eq!(told[1], "Command 1-2 finished (failed): bun test");
        assert_eq!(told[2], "Command 1-3 finished (timed out): bun run long…");
        assert_eq!(told[3], "Command 1-4 finished (failed)");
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
            json!({ "engine": "codex", "code": 3, "reason": "end of stream",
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
            json!({ "engine": "codex", "error": "ACP agent stopped: end of stream" }),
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
                    "codex · code 3 · end of stream · panic: [secret expurgé]"
                ),
                ("task.engine_restarted", "codex 1/3 5"),
                ("task.engine_exited", "claude · cap · budget spent"),
                (
                    "task.engine_restart_failed",
                    "codex · ACP agent stopped: end of stream"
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
            json!({ "target": "aaaa", "backup": "eeee", "error": "folder changed" }),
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
        add(
            "t6",
            "task.created",
            json!({ "forkedFrom": { "task": "t4", "checkpoint": "aaaa", "turn": 1, "before": 3 },
                    "rules": { "truncated": false, "files": [], "limit": 10 } }),
        );
        add(
            "t7",
            "task.forked",
            json!({ "to": "t8", "checkpoint": "aaaa", "turn": 0, "before": 1 }),
        );
        let notices = |task: &str| -> Vec<(String, String)> {
            let entries = project(&journal.task_events(task).unwrap());
            // A client keeps one entry per `seq`: an event that says two things says them in one.
            let seqs: std::collections::HashSet<i64> = entries.iter().map(|e| e.seq).collect();
            assert_eq!(seqs.len(), entries.len(), "{entries:?}");
            entries
                .into_iter()
                .flat_map(|e| e.content)
                .map(|block| match block {
                    Block::Notice { kind, text } => (kind, text),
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
                pair("checkpoint.restore_failed", "folder changed"),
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
        // Started again from a message: the notice names it, whatever the numbers skip.
        let chosen = "forked from t4 at turn 1, before turn 3";
        assert_eq!(
            notices("t6").last(),
            Some(&pair("task.forked_from", chosen))
        );
        let start = "forked to t8 at the start of the task, before turn 1";
        assert_eq!(notices("t7"), [pair("task.forked", start)]);
    }

    /// A turn the client named reads as such, with what became of its files; without a name,
    /// as the return to a checkpoint it is.
    #[test]
    fn a_turn_taken_back_by_name_says_so_and_what_became_of_its_files() {
        let edit = |reverted: bool, files: Value, count: usize| {
            json!({ "target": "bbbb", "turn": 2, "backup": "cccc",
                    "files": vec![json!({ "status": "M", "path": "a" }); count],
                    "turnEdit": { "turn": 3, "reverted": reverted, "files": files } })
        };
        assert_notices(
            &[
                (4, "checkpoint.restored", edit(true, json!("kept"), 0)),
                (4, "checkpoint.restored", edit(false, json!("kept"), 0)),
                (4, "checkpoint.restored", edit(true, json!("restored"), 2)),
                (4, "checkpoint.restored", edit(false, json!("restored"), 2)),
                (4, "checkpoint.restored", edit(true, json!("restored"), 1)),
                (4, "checkpoint.restored", edit(false, json!("restored"), 0)),
                (4, "checkpoint.restored", edit(true, Value::Null, 0)),
            ],
            &[
                ("turn.undone", "Message 3 undone · files kept as they were"),
                (
                    "turn.redone",
                    "Message 3 restored · files kept as they were",
                ),
                ("turn.undone", "Message 3 undone · 2 files reverted"),
                ("turn.redone", "Message 3 restored · 2 files restored"),
                ("turn.undone", "Message 3 undone · 1 file reverted"),
                ("turn.redone", "Message 3 restored · no file had to change"),
                (
                    "checkpoint.restored",
                    "restored to turn 2 · 0 file(s) · backup cccc",
                ),
            ],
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
                    Block::Plan { .. } => "plan",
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
