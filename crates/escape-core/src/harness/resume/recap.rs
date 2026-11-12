//! The recap of the earlier turns given to an engine that starts a new conversation.

use escape_store::journal::Event;
use serde_json::Value;

/// Longest recap given to the engine; the oldest turns go first.
const RECAP_MAX_CHARS: usize = 12_000;
/// Share of the recap given to the list of changed files; the turns keep the rest.
const FILES_MAX_CHARS: usize = RECAP_MAX_CHARS / 4;
/// Room kept for the "earlier turn(s) left out" line and the blank lines.
const OMITTED_SLACK: usize = 100;
/// Longest request or answer kept for one turn.
const PART_MAX_CHARS: usize = 2_000;

fn capped(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let kept: String = text.chars().take(max).collect();
    format!("{kept} […]")
}

pub(crate) fn text<'a>(payload: &'a Value, key: &str) -> &'a str {
    payload[key].as_str().unwrap_or_default()
}

/// One earlier turn as the journal kept it.
struct PastTurn {
    n: u32,
    request: String,
    answer: Option<String>,
    failure: Option<String>,
    /// `turn.finished`, `turn.failed` or `turn.interrupted` was written.
    ended: bool,
    /// The app stopped mid-turn (`turn.interrupted`, or no end at all).
    pub(crate) interrupted: bool,
}

impl PastTurn {
    fn render(&self) -> String {
        let n = self.n;
        let mut part = format!("Turn {n} request:\n{}\n", self.request);
        if let Some(answer) = &self.answer {
            part.push_str(&format!("Your last message in turn {n}:\n{answer}\n"));
        }
        if let Some(failure) = &self.failure {
            part.push_str(&format!("Turn {n} failed: {failure}\n"));
        } else if self.interrupted || !self.ended {
            part.push_str(&format!(
                "Turn {n} was cut off when escape stopped: its last cell may not have \
                 finished and no checkpoint covers it. Check the worktree before going on.\n"
            ));
        }
        part
    }
}

/// The files changed, as many as fit in `FILES_MAX_CHARS`, then how many are left out.
fn files_line(list: &[String]) -> String {
    let mut shown = 0;
    let mut used = 0;
    for path in list {
        // ", " between two paths.
        if used + path.len() + 2 > FILES_MAX_CHARS {
            break;
        }
        used += path.len() + 2;
        shown += 1;
    }
    let mut line = format!(
        "Files changed since the task base: {}",
        list[..shown].join(", ")
    );
    if shown < list.len() {
        line.push_str(&format!(
            " … and {} more file(s) omitted",
            list.len() - shown
        ));
    }
    line.push('.');
    line
}

/// `status path` of each change a checkpoint or a restore journaled.
fn changed(payload: &Value) -> Vec<String> {
    let list = payload["changes"].as_array().map_or(&[][..], Vec::as_slice);
    list.iter()
        .map(|c| format!("{} {}", text(c, "status"), text(c, "path")))
        .collect()
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// A restore between two turns, as the engine reads it.
fn restored_part(payload: &Value) -> String {
    let target = match payload["turn"].as_u64() {
        Some(0) => "the start of the task".to_owned(),
        Some(n) => format!("the checkpoint of turn {n}"),
        None => format!("checkpoint {}", short(text(payload, "target"))),
    };
    format!(
        "Then the user restored the task folder to {target}: what later turns changed is gone \
         from the folder, kept in checkpoint {}.\n",
        short(text(payload, "backup"))
    )
}

/// What happened in a task, in order: its turns and the restores between them.
enum Part {
    Turn(PastTurn),
    Restored(String),
}

impl Part {
    fn render(&self) -> String {
        match self {
            Part::Turn(turn) => turn.render(),
            Part::Restored(text) => text.clone(),
        }
    }
}

const REOPENED: &str = "This task was reopened after the harness restarted. Your earlier \
    conversation is gone; below is what the journal kept of it. The worktree still holds every \
    change of the earlier turns. The Python kernel is new: variables, imports and files kept in \
    memory by earlier cells are gone.";

const RESTARTED: &str = "Your engine process stopped and escape started a new one: your earlier \
    conversation is gone; below is what the journal kept of it. The worktree still holds every \
    change of the earlier turns. The Python kernel was not restarted with the engine: what \
    earlier cells kept in memory is still there, unless a cell result says the kernel restarted.";

/// Share of a reopened fork's recap given to the recap it started with.
const FORKED_MAX_CHARS: usize = RECAP_MAX_CHARS / 3;

/// The engine reads this, so it is in English. Each turn keeps its request,
/// the last message of the engine, a failure or an interruption, and each
/// restore its place between them; then the files changed since the task base,
/// from the last checkpoint or restore. A fork starts with the recap it got:
/// opened for its first turn, with nothing of its own yet, that recap as is.
pub fn recap(events: &[Event]) -> String {
    recap_after(REOPENED, events)
}

/// The recap an engine started again in the same session reads (DEV-ESC-100): the same
/// as [`recap`], but the kernel and its state are still there.
pub fn restart_recap(events: &[Event]) -> String {
    recap_after(RESTARTED, events)
}

fn recap_after(head: &str, events: &[Event]) -> String {
    let forked = events
        .iter()
        .find(|e| e.kind == "task.created")
        .and_then(|e| e.payload["forkedFrom"]["recap"].as_str());
    let own = |kind: &str| events.iter().any(|e| e.kind == kind);
    if let Some(told) = forked.filter(|_| !own("turn.started") && !own("checkpoint.restored")) {
        return capped(told, RECAP_MAX_CHARS - OMITTED_SLACK);
    }
    let before = forked.map(|recap| {
        format!(
            "Before its own turns, this task was forked from another one and told:\n\n{}\n",
            capped(recap, FORKED_MAX_CHARS)
        )
    });
    let recap = compose(head, before.as_deref(), events);
    // A plan of workers it declared and that is not finished: carried on, not declared
    // again. Without the `orchestration` feature there is no `wait` to carry it on.
    #[cfg(feature = "orchestration")]
    if let Some(plan) = crate::harness::recap_line(events) {
        return format!("{recap}\n\n{plan}");
    }
    recap
}

/// The recap a fork starts with: the turns of task `source` up to the
/// checkpoint it starts from (`events`, cut there), named by `at`.
pub fn fork_recap(events: &[Event], source: &str, at: &str) -> String {
    let head = format!(
        "This task is a fork of task {source}, started from {at}. That conversation is gone; \
         below is what its journal kept up to that checkpoint. The worktree holds the files of \
         that checkpoint. The Python kernel is new: variables, imports and files kept in memory \
         by earlier cells are gone."
    );
    compose(&head, None, events)
}

fn compose(head: &str, before: Option<&str>, events: &[Event]) -> String {
    let mut past: Vec<Part> = Vec::new();
    let mut changes = None;
    for event in events {
        let current = match past.last_mut() {
            Some(Part::Turn(turn)) if !turn.ended => Some(turn),
            _ => None,
        };
        match event.kind.as_str() {
            "turn.started" => past.push(Part::Turn(PastTurn {
                n: event.turn.unwrap_or(0),
                request: capped(text(&event.payload, "consigne"), PART_MAX_CHARS),
                answer: None,
                failure: None,
                ended: false,
                interrupted: false,
            })),
            "engine.message" => {
                if let Some(turn) = current {
                    turn.answer = Some(capped(text(&event.payload, "text"), PART_MAX_CHARS));
                }
            }
            "turn.failed" => {
                if let Some(turn) = current {
                    turn.failure = Some(capped(text(&event.payload, "error"), PART_MAX_CHARS));
                    turn.ended = true;
                }
            }
            "turn.finished" => {
                if let Some(turn) = current {
                    turn.ended = true;
                }
            }
            // Still rendered as cut off; it only closes the turn for what follows.
            "turn.interrupted" => {
                if let Some(turn) = current {
                    turn.interrupted = true;
                    turn.ended = true;
                }
            }
            "checkpoint.restored" => {
                past.push(Part::Restored(restored_part(&event.payload)));
                changes = Some(changed(&event.payload));
            }
            "checkpoint.created" => {
                changes = event.payload["changes"]
                    .as_array()
                    .map(|_| changed(&event.payload));
            }
            _ => {}
        }
    }
    let turns: Vec<String> = past.iter().map(Part::render).collect();

    let files = match changes {
        Some(list) if !list.is_empty() => files_line(&list),
        Some(_) => "No file differs from the task base.".to_owned(),
        None => "No checkpoint was recorded.".to_owned(),
    };
    // Newest turns first when the budget is short; shown back in order.
    // The slack covers the "left out" line and the blank lines between parts.
    let before_len = before.map_or(0, |b| b.len() + 1);
    let mut budget =
        RECAP_MAX_CHARS.saturating_sub(head.len() + before_len + files.len() + OMITTED_SLACK);
    let mut kept: Vec<&String> = Vec::new();
    for part in turns.iter().rev() {
        // Each part ends with a line break of its own.
        if part.len() + 1 > budget {
            break;
        }
        budget -= part.len() + 1;
        kept.push(part);
    }
    kept.reverse();
    let mut out = format!("{head}\n\n");
    if let Some(before) = before {
        out.push_str(before);
        out.push('\n');
    }
    if kept.len() < turns.len() {
        out.push_str(&format!(
            "({} earlier turn(s) left out.)\n\n",
            turns.len() - kept.len()
        ));
    }
    for part in kept {
        out.push_str(part);
        out.push('\n');
    }
    out.push_str(&files);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::event;
    use serde_json::json;

    #[test]
    fn the_recap_keeps_each_request_its_last_answer_and_the_files() {
        let events = vec![
            event(1, None, "task.created", json!({})),
            event(
                2,
                Some(1),
                "turn.started",
                json!({ "consigne": "Fix mean" }),
            ),
            event(3, Some(1), "engine.message", json!({ "text": "Reading" })),
            event(
                4,
                Some(1),
                "engine.message",
                json!({ "text": "Fixed, 2 tests pass" }),
            ),
            event(
                5,
                Some(1),
                "checkpoint.created",
                json!({ "changes": [
                { "status": "M", "path": "stats.py" }, { "status": "A", "path": "test_stats.py" } ] }),
            ),
            event(6, Some(1), "turn.finished", json!({})),
            event(
                6,
                Some(2),
                "turn.started",
                json!({ "consigne": "Add median" }),
            ),
            event(
                7,
                Some(2),
                "turn.failed",
                json!({ "error": "engine timeout" }),
            ),
            event(8, None, "task.closed", json!({})),
        ];
        let recap = recap(&events);
        assert!(recap.contains("Turn 1 request:\nFix mean"));
        assert!(recap.contains("Your last message in turn 1:\nFixed, 2 tests pass"));
        assert!(
            !recap.contains("Reading"),
            "only the last message of a turn"
        );
        assert!(recap.contains("Turn 2 request:\nAdd median"));
        assert!(recap.contains("Turn 2 failed: engine timeout"));
        assert!(recap.ends_with("Files changed since the task base: M stats.py, A test_stats.py."));
        assert!(recap.find("Turn 1").unwrap() < recap.find("Turn 2").unwrap());
    }

    #[test]
    fn a_turn_cut_off_by_the_app_stopping_is_named_as_such() {
        let events = vec![
            event(
                1,
                Some(1),
                "turn.started",
                json!({ "consigne": "Fix mean" }),
            ),
            event(2, Some(1), "engine.message", json!({ "text": "Fixed" })),
            event(3, Some(1), "turn.finished", json!({})),
            event(
                4,
                Some(2),
                "turn.started",
                json!({ "consigne": "Add median" }),
            ),
            event(
                5,
                Some(2),
                "engine.message",
                json!({ "text": "Writing median" }),
            ),
            event(6, None, "task.reopened", json!({ "turns": 2 })),
        ];
        let recap = recap(&events);
        assert!(!recap.contains("Turn 1 was cut off"));
        assert!(recap.contains("Your last message in turn 2:\nWriting median"));
        assert!(recap.contains("Turn 2 was cut off when escape stopped"));
    }

    #[test]
    fn thousands_of_changed_paths_stay_within_the_recap_limit() {
        let changes: Vec<Value> = (0..5_000)
            .map(
                |n| json!({ "status": "M", "path": format!("src/{}/file-{n}.rs", "d".repeat(70)) }),
            )
            .collect();
        let events = vec![
            event(1, Some(1), "turn.started", json!({ "consigne": "Old" })),
            event(2, Some(1), "turn.finished", json!({})),
            event(3, Some(2), "turn.started", json!({ "consigne": "Recent" })),
            event(
                4,
                Some(2),
                "checkpoint.created",
                json!({ "changes": changes }),
            ),
            event(5, Some(2), "turn.finished", json!({})),
        ];
        let recap = recap(&events);
        assert!(recap.len() <= RECAP_MAX_CHARS, "{}", recap.len());
        assert!(recap.contains("Turn 2 request:\nRecent"));
        assert!(recap.contains("M src/"));
        assert!(recap.contains("more file(s) omitted"), "{recap}");
        assert!(!recap.contains("file-4999.rs"));
    }

    #[test]
    fn a_long_history_keeps_the_newest_turns_within_budget() {
        let long = "x".repeat(PART_MAX_CHARS * 3);
        let mut events = Vec::new();
        for n in 1..=20u32 {
            events.push(event(
                n as i64,
                Some(n),
                "turn.started",
                json!({ "consigne": long }),
            ));
        }
        let recap = recap(&events);
        assert!(recap.len() <= RECAP_MAX_CHARS, "{}", recap.len());
        assert!(recap.contains("Turn 20 request"));
        assert!(!recap.contains("Turn 1 request"));
        assert!(recap.contains("earlier turn(s) left out"));
        assert!(recap.contains("No checkpoint was recorded."));
    }

    #[test]
    fn a_restore_takes_its_place_between_the_turns_and_sets_the_files() {
        let events = vec![
            event(1, Some(1), "turn.started", json!({ "consigne": "One" })),
            event(
                2,
                Some(1),
                "checkpoint.created",
                json!({ "changes": [{ "status": "A", "path": "a.txt" }] }),
            ),
            event(3, Some(1), "turn.finished", json!({})),
            event(4, Some(2), "turn.started", json!({ "consigne": "Two" })),
            event(
                5,
                Some(2),
                "checkpoint.created",
                json!({ "changes": [{ "status": "A", "path": "a.txt" }, { "status": "A", "path": "b.txt" }] }),
            ),
            event(6, Some(2), "turn.finished", json!({})),
            event(
                7,
                None,
                "checkpoint.restored",
                json!({ "turn": 1, "backup": "0123456789abcdef", "changes": [{ "status": "A", "path": "a.txt" }] }),
            ),
        ];
        let recap = recap(&events);
        let restored = recap
            .find("restored the task folder to the checkpoint of turn 1")
            .unwrap();
        assert!(recap.find("Turn 2 request").unwrap() < restored, "{recap}");
        assert!(
            recap.contains("kept in checkpoint 0123456789ab."),
            "{recap}"
        );
        assert!(recap.ends_with("Files changed since the task base: A a.txt."));
    }

    #[test]
    fn a_fork_has_its_own_head_and_keeps_it_once_reopened() {
        let source = vec![
            event(1, Some(1), "turn.started", json!({ "consigne": "Write a" })),
            event(2, Some(1), "engine.message", json!({ "text": "Done" })),
            event(3, Some(1), "turn.finished", json!({})),
        ];
        let told = fork_recap(&source, "src-1", "the checkpoint of turn 1");
        assert!(told.starts_with(
            "This task is a fork of task src-1, started from the checkpoint of turn 1."
        ));
        assert!(told.contains("Turn 1 request:\nWrite a"));
        assert!(!told.contains("cut off"), "{told}");

        let fork = vec![
            event(
                10,
                None,
                "task.created",
                json!({ "forkedFrom": { "recap": told } }),
            ),
            event(
                11,
                Some(1),
                "turn.started",
                json!({ "consigne": "Write b" }),
            ),
            event(12, Some(1), "turn.finished", json!({})),
        ];
        let again = recap(&fork);
        assert!(again.starts_with("This task was reopened"));
        let origin = again.find("Turn 1 request:\nWrite a").unwrap();
        assert!(
            origin < again.find("Turn 1 request:\nWrite b").unwrap(),
            "{again}"
        );

        let long = "x".repeat(RECAP_MAX_CHARS * 2);
        let fork = vec![event(
            1,
            None,
            "task.created",
            json!({ "forkedFrom": { "recap": long } }),
        )];
        assert!(recap(&fork).len() <= RECAP_MAX_CHARS);
    }

    /// Opened for its first turn, a fork is told what it was told when forked, not that
    /// it was reopened: that recap already says where it comes from.
    #[test]
    fn a_fork_opened_for_its_first_turn_gets_its_recap_as_is() {
        let told = "This task is a fork of task src-1, started from the checkpoint of turn 1.\n\nTurn 1 request:\nWrite a";
        let created = event(
            1,
            None,
            "task.created",
            json!({ "forkedFrom": { "recap": told } }),
        );
        assert_eq!(recap(std::slice::from_ref(&created)), told);
        // Brought back to a checkpoint before its first turn: the restore is told too.
        let restored = vec![
            created,
            event(
                2,
                None,
                "checkpoint.restored",
                json!({ "target": "a1a1a1a", "turn": 0, "backup": "b2b2b2b", "files": [] }),
            ),
        ];
        let again = recap(&restored);
        assert!(again.starts_with("This task was reopened"), "{again}");
        assert!(again.contains("Turn 1 request:\nWrite a"), "{again}");
    }
}
