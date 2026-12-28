//! The recap of the earlier turns given to an engine that starts a new conversation.

use crate::harness::checkpoints::kept_files;
use orcharness_kernel_store::journal::Event;
use orcharness_kernel_store::turn_edits::{change, TurnEdits};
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
    mail: String,
    messaging: String,
    answer: Option<String>,
    failure: Option<String>,
    /// `turn.finished`, `turn.failed` or `turn.interrupted` was written.
    ended: bool,
    /// The app stopped mid-turn (`turn.interrupted`, or no end at all).
    pub(crate) interrupted: bool,
    pending_at_snapshot: bool,
}

impl PastTurn {
    fn render(&self) -> String {
        let n = self.n;
        let mut part = format!("Turn {n} request:\n");
        if !self.mail.is_empty() {
            part.push_str(&format!("{}\n\n", self.mail));
        }
        part.push_str(&format!("{}\n", self.request));
        if !self.messaging.is_empty() {
            part.push_str(&format!(
                "Messaging tool results in turn {n} (agent content):\n{}\n",
                self.messaging
            ));
        }
        if let Some(answer) = &self.answer {
            part.push_str(&format!("Your last message in turn {n}:\n{answer}\n"));
        }
        if let Some(failure) = &self.failure {
            part.push_str(&format!("Turn {n} failed: {failure}\n"));
        } else if self.pending_at_snapshot && !self.ended {
            part.push_str(&format!(
                "Turn {n} had not ended when the snapshot was taken.\n"
            ));
        } else if self.interrupted || !self.ended {
            part.push_str(&format!(
                "Turn {n} was cut off when orcharness stopped: its last cell may not have \
                 finished and no checkpoint covers it. Check the worktree before going on.\n"
            ));
        }
        part
    }
}

fn fit_latest_turn(turn: &mut PastTurn, budget: usize) -> String {
    // The latest human instruction has priority over agent content.
    // Shrink optional fields before ever considering an older turn.
    for field in 0..4 {
        let excess = (turn.render().chars().count() + 1).saturating_sub(budget);
        if excess == 0 {
            break;
        }
        let value = match field {
            0 => &mut turn.mail,
            1 => match turn.answer.as_mut() {
                Some(value) => value,
                None => continue,
            },
            2 => &mut turn.messaging,
            _ => match turn.failure.as_mut() {
                Some(value) => value,
                None => continue,
            },
        };
        let keep = value.chars().count().saturating_sub(excess);
        *value = if keep < 4 {
            String::new()
        } else {
            capped(value, keep - 4)
        };
    }
    turn.render()
}

/// The files changed, as many as fit in `FILES_MAX_CHARS`, then how many are left out.
fn files_line(list: &[String], size: impl Fn(&str) -> usize) -> String {
    let mut shown = 0;
    let mut used = 0;
    for path in list {
        // ", " between two paths.
        if used + size(path) + 2 > FILES_MAX_CHARS {
            break;
        }
        used += size(path) + 2;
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

/// Turns taken back with the files left as they were, where they stood: the engine is not told
/// what they said, only that the folder may hold more than the turns it reads.
const TAKEN_BACK: &str = "Then the user took back what came next in the conversation. The task \
    folder was left as it was: it may hold changes the turns shown here do not explain. Read a \
    file before relying on it.\n";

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
    memory by earlier cells are gone, except the variables the first cell's result says were \
    restored.";

const RESTARTED: &str =
    "Your engine process stopped and orcharness started a new one: your earlier \
    conversation is gone; below is what the journal kept of it. The worktree still holds every \
    change of the earlier turns. The Python kernel was not restarted with the engine: what \
    earlier cells kept in memory is still there, unless a cell result says the kernel restarted.";

const RENEWED: &str = "Your earlier conversation was ended because the task folder was \
    restored to a checkpoint or rebased: it held turns whose files are gone or moved. Below is \
    what the journal kept of it. The worktree holds the files as they are now. The Python \
    kernel may be new: inspect its state before relying on earlier variables.";

const EDITED: &str = "Your earlier conversation was ended because the user changed which turns it \
    holds. Below is what the journal kept of the turns that remain. The task folder was left as \
    it was. The Python kernel is new: variables, imports and files kept in memory by earlier \
    cells are gone.";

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

pub(in crate::harness) fn side_question_recap(events: &[Event]) -> String {
    recap_snapshot("Recorded conversation and file changes:", events, true)
}

/// The recap a new engine reads after a checkpoint restore or a rebase of an open task
/// ended the conversation of the one before, or after the user changed its turns alone.
pub fn renewed_recap(events: &[Event]) -> String {
    let ended = events
        .iter()
        .rev()
        .find(|e| matches!(e.kind.as_str(), "checkpoint.restored" | "task.rebased"));
    let head = if ended.is_some_and(kept_files) {
        EDITED
    } else {
        RENEWED
    };
    recap_after(head, events)
}

/// The recap the engine a session switched to between two turns reads: the same turns as
/// [`restart_recap`], bounded the same way (the oldest turns left out first, and said), with
/// a head that names both engines. The kernel and its state are still there.
pub fn switched_recap(events: &[Event], from: &str, to: &str) -> String {
    let head = format!(
        "The user switched this task from {from} to you ({to}) between two turns, in the same \
         session. You did not take part in the earlier conversation; below is what the journal \
         kept of it. The worktree still holds every change of the earlier turns. The Python \
         kernel was not restarted with the engine: what earlier cells kept in memory is still \
         there, unless a cell result says the kernel restarted. Go on from where the task \
         stands; do not redo work the turns below finished."
    );
    recap_after(&head, events)
}

fn recap_after(head: &str, events: &[Event]) -> String {
    recap_snapshot(head, events, false)
}

fn recap_snapshot(head: &str, events: &[Event], current: bool) -> String {
    let events = crate::harness::fresh::conversation(events);
    let edits = TurnEdits::read(events);
    if events.first().is_some_and(crate::harness::fresh::boundary) {
        let pending = crate::harness::mail::undispatched_turns(events);
        if !events.iter().any(|e| {
            e.kind == "turn.started"
                && edits.keeps(e)
                && e.turn.is_some_and(|turn| !pending.contains(&turn))
        }) {
            return String::new();
        }
    }
    let events: Vec<_> = events
        .iter()
        .filter(|event| edits.keeps(event))
        .cloned()
        .collect();
    let events = events.as_slice();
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
    let recap = compose(
        head,
        before.as_deref(),
        events,
        &left_behind(events),
        current,
    );
    // A plan of workers it declared and that is not finished: carried on, not declared
    // again. Without the `orchestration` feature there is no `wait` to carry it on.
    #[cfg(feature = "orchestration")]
    if let Some(plan) = crate::harness::recap_line(events) {
        return format!("{recap}\n\n{plan}");
    }
    recap
}

/// What removed features left behind and will never come: said, so the model does not
/// wait for it or rely on it. Counted in the recap's budget, never the messages' text.
/// Also read by a session with `runtime.context`, whose engine gets no recap.
pub fn left_behind(events: &[Event]) -> String {
    let events = crate::harness::fresh::conversation(events);
    let mut notes = String::new();
    let mail = crate::harness::mail::undelivered_mail(events);
    if !mail.is_empty() {
        let list: Vec<String> = mail
            .iter()
            .map(|(kind, id, from)| format!("{kind} {id} from {from}"))
            .collect();
        notes.push_str(&format!(
            "\n\nMessages sent to you through coordination mail, a removed feature, were never \
             delivered and never will be: {}. Their text is not shown; tell the user.",
            capped(&list.join(", "), PART_MAX_CHARS)
        ));
    }
    if events.iter().any(|e| e.kind == "kernel.state_saved") {
        notes.push_str(
            "\n\nPython data saved by earlier cells (`rlm.state_save`, a removed feature) is \
             unavailable too: compute it again, or tell the user if it cannot be.",
        );
    }
    notes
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
    compose(
        &head,
        None,
        crate::harness::fresh::conversation(events),
        "",
        false,
    )
}

/// The recap a variant starts with: the turns of task `source` up to `turn` (`events`, cut
/// there), with the files of that moment or a copy of the source's current ones (`kept`).
pub fn variant_recap(events: &[Event], source: &str, turn: u32, kept: bool) -> String {
    let at = match turn {
        0 => "its start".to_owned(),
        turn => format!("the end of its turn {turn}"),
    };
    let files = if kept {
        "The task folder holds a copy of the files that task has now: it may hold changes the \
         turns shown here do not explain. Read a file before relying on it."
    } else {
        "The task folder holds the files of that moment."
    };
    let head = format!(
        "This task goes on from task {source}, back to {at}. That conversation is gone; below is \
         what its journal kept up to that point. {files} The Python kernel is new: variables, \
         imports and files kept in memory by earlier cells are gone."
    );
    compose(
        &head,
        None,
        crate::harness::fresh::conversation(events),
        "",
        false,
    )
}

/// `after`: notes that end the recap, within its budget.
fn compose(
    head: &str,
    before: Option<&str>,
    events: &[Event],
    after: &str,
    pending_at_snapshot: bool,
) -> String {
    // Preserve the legacy selection for sessions that never used messaging.
    // Messaging histories use characters for every share of the recap budget.
    let messaging = events
        .iter()
        .any(|e| matches!(e.kind.as_str(), "mail.sent" | "mail.read" | "mail.done"));
    let size = |text: &str| {
        if messaging {
            text.chars().count()
        } else {
            text.len()
        }
    };
    let mut past: Vec<Part> = Vec::new();
    let replayable = crate::harness::steering::replayable(events);
    let mut changes = None;
    let undispatched = crate::harness::mail::undispatched_turns(events);
    let edits = TurnEdits::read(events);
    for event in events
        .iter()
        .filter(|event| event.turn.is_none_or(|turn| !undispatched.contains(&turn)))
    {
        let current = match past.last_mut() {
            Some(Part::Turn(turn)) if !turn.ended => Some(turn),
            _ => None,
        };
        match event.kind.as_str() {
            "turn.started" => past.push(Part::Turn(PastTurn {
                n: event.turn.unwrap_or(0),
                request: capped(text(&event.payload, "consigne"), PART_MAX_CHARS),
                mail: capped(
                    &crate::harness::mail::historical_mail(events, event),
                    PART_MAX_CHARS,
                ),
                messaging: String::new(),
                answer: None,
                failure: None,
                ended: false,
                interrupted: false,
                pending_at_snapshot,
            })),
            "tool.result" => {
                // Only results with a durable messaging receipt enter the standard
                // recap. Other tool output keeps the legacy recap unchanged.
                if let Some(turn) = current {
                    if let Some(result) =
                        crate::harness::mail::historical_tool_result(events, event)
                    {
                        if !turn.messaging.is_empty() {
                            turn.messaging.push('\n');
                        }
                        turn.messaging.push_str(&result);
                        turn.messaging = capped(&turn.messaging, PART_MAX_CHARS);
                    }
                }
            }
            "turn.steered" if replayable(event) => {
                if let Some(turn) = current {
                    let update = text(&event.payload, "text");
                    turn.request = capped(
                        &format!("{}\nUser follow-up:\n{update}", turn.request),
                        PART_MAX_CHARS,
                    );
                }
            }
            "engine.message" | "engine.plan" => {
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
            // Only the conversation changed: nothing to tell once the turn is back, and
            // several turns taken back in a row are told once.
            "checkpoint.restored" if kept_files(event) => {
                let gone = change(event).is_some_and(|(turn, _)| edits.is_reverted(turn));
                let told = matches!(past.last(), Some(Part::Restored(text)) if text == TAKEN_BACK);
                if gone && !told {
                    past.push(Part::Restored(TAKEN_BACK.to_owned()));
                }
                changes = Some(changed(&event.payload));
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

    let files = match changes {
        Some(list) if !list.is_empty() => files_line(&list, size),
        Some(_) => "No file differs from the task base.".to_owned(),
        None => "No checkpoint was recorded.".to_owned(),
    };
    // Newest turns first when the budget is short; shown back in order.
    // The slack covers the "left out" line and the blank lines between parts.
    let before_len = before.map_or(0, |b| size(b) + 1);
    let mut budget = RECAP_MAX_CHARS
        .saturating_sub(size(head) + before_len + size(&files) + size(after) + OMITTED_SLACK);
    let count = past.len();
    let mut kept: Vec<String> = Vec::new();
    for part in past.iter_mut().rev() {
        let mut rendered = part.render();
        if messaging && kept.is_empty() && size(&rendered) + 1 > budget {
            if let Part::Turn(turn) = part {
                rendered = fit_latest_turn(turn, budget);
            }
        }
        // Each part ends with a line break of its own.
        if size(&rendered) + 1 > budget {
            break;
        }
        budget -= size(&rendered) + 1;
        kept.push(rendered);
    }
    kept.reverse();
    let mut out = format!("{head}\n\n");
    if let Some(before) = before {
        out.push_str(before);
        out.push('\n');
    }
    if kept.len() < count {
        out.push_str(&format!(
            "({} earlier turn(s) left out.)\n\n",
            count - kept.len()
        ));
    }
    for part in kept {
        out.push_str(&part);
        out.push('\n');
    }
    out.push_str(&files);
    out.push_str(after);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::event;
    use serde_json::json;

    #[test]
    fn fresh_context_excludes_the_prefix_even_before_dispatch_or_after_undo() {
        let mut events = vec![
            event(
                1,
                None,
                "task.created",
                json!({"forkedFrom":{"recap":"OLD-FORK"}}),
            ),
            event(
                2,
                Some(1),
                "turn.started",
                json!({"consigne":"OLD-REQUEST"}),
            ),
            event(3, Some(1), "engine.message", json!({"text":"OLD-REPLY"})),
            event(4, Some(1), "turn.finished", json!({})),
            event(
                5,
                None,
                "turn.queued_by_user",
                json!({"admissionId":"a","freshContext":true}),
            ),
        ];
        assert!(recap(&events[..4]).contains("OLD-REQUEST"));
        assert!(recap(&events).is_empty(), "{}", recap(&events));
        for kind in ["turn.admission_failed", "turn.interrupted"] {
            let mut failed = events.clone();
            failed.push(event(
                6,
                Some(2),
                "turn.started",
                json!({"admissionId":"a","admissionPending":true,"consigne":"NOT-SENT"}),
            ));
            failed.push(event(7, Some(2), kind, json!({"admissionId":"a"})));
            assert!(recap(&failed).is_empty());
            assert!(restart_recap(&failed).is_empty());
        }
        events.extend([
            event(
                6,
                Some(2),
                "turn.started",
                json!({"consigne":"FRESH","freshContext":true}),
            ),
            event(7, Some(2), "engine.message", json!({"text":"NEW-REPLY"})),
            event(8, Some(2), "turn.finished", json!({})),
        ]);
        for text in [
            recap(&events),
            restart_recap(&events),
            renewed_recap(&events),
            side_question_recap(&events),
            switched_recap(&events, "Claude", "Codex"),
            variant_recap(&events, "source", 2, true),
            fork_recap(&events, "source", "point"),
        ] {
            assert!(!text.contains("OLD-"), "{text}");
            assert!(
                text.contains("FRESH") && text.contains("NEW-REPLY"),
                "{text}"
            );
        }
        for reverted in [true, false] {
            events.push(event(
                if reverted { 9 } else { 10 },
                None,
                "checkpoint.restored",
                json!({"turnEdit":{"turn":2,"reverted":reverted,"files":"kept"}}),
            ));
            let text = renewed_recap(&events);
            assert!(!text.contains("OLD-"), "{text}");
            assert_eq!(text.contains("FRESH"), !reverted);
        }
    }

    /// The user changed the turns and left the files: the engine is told the folder may hold
    /// more, once, and never what the turns taken back said.
    #[test]
    fn a_turn_taken_back_with_its_files_kept_is_told_without_its_text() {
        let turn = |seq: i64, n: u32| {
            [
                event(
                    seq,
                    Some(n),
                    "turn.started",
                    json!({ "consigne": format!("Request {n}.") }),
                ),
                event(
                    seq + 1,
                    Some(n),
                    "engine.message",
                    json!({ "text": format!("Answer {n}.") }),
                ),
                event(seq + 2, Some(n), "turn.finished", json!({})),
            ]
        };
        let edit = |seq: i64, n: u32, reverted: bool, files: &str| {
            event(
                seq,
                None,
                "checkpoint.restored",
                json!({ "target": "b1", "turn": null, "backup": "b1", "commit": "b1", "files": [],
                        "changes": [{ "status": "A", "path": "left.txt" }],
                        "turnEdit": { "turn": n, "reverted": reverted, "files": files } }),
            )
        };
        let mut events = vec![event(1, None, "task.created", json!({}))];
        for (seq, n) in [(2, 1), (5, 2), (8, 3)] {
            events.extend(turn(seq, n));
        }
        events.push(edit(11, 3, true, "kept"));
        events.push(edit(12, 2, true, "kept"));
        let told = renewed_recap(&events);
        assert!(told.starts_with(EDITED), "{told}");
        assert!(told.contains("Request 1.") && told.contains("Answer 1."));
        assert!(
            !told.contains("Request 2.") && !told.contains("Answer 3."),
            "{told}"
        );
        assert_eq!(told.matches(TAKEN_BACK.trim_end()).count(), 1, "{told}");
        assert!(told.contains("A left.txt"), "{told}");
        // Reopened later: the same, under the head of a reopening.
        assert!(recap(&events).contains(TAKEN_BACK.trim_end()));

        events.push(edit(13, 2, false, "kept"));
        events.push(edit(14, 3, false, "kept"));
        let back = renewed_recap(&events);
        assert!(
            back.contains("Request 2.") && back.contains("Answer 3."),
            "{back}"
        );
        assert!(!back.contains("took back"), "{back}");
        // Its files restored, a turn taken back reads as any return to a checkpoint.
        events.push(edit(15, 3, true, "restored"));
        let restored = renewed_recap(&events);
        assert!(restored.starts_with(RENEWED), "{restored}");
        assert!(!restored.contains("Request 3."), "{restored}");
    }

    /// Mail an earlier version left pending, and Python data it saved, will never come
    /// back: the recap says so, without the text of the messages.
    #[test]
    fn a_reopened_recap_names_what_removed_features_left_pending() {
        let mail = |seq: i64, id: &str, kind: &str, text: &str| {
            event(
                seq,
                None,
                "mail.sent",
                json!({"id": id, "from": "w", "to": "t", "kind": kind, "text": text}),
            )
        };
        let events = [
            event(1, Some(1), "turn.started", json!({"consigne": "Go"})),
            event(2, Some(1), "kernel.state_saved", json!({"name": "rows"})),
            event(3, Some(1), "turn.finished", json!({})),
            mail(4, "q-1", "question", "secret question text"),
            mail(5, "m-2", "message", "read already"),
            event(6, None, "mail.read", json!({"ids": ["m-2"]})),
        ];
        let text = recap(&events);
        assert!(text.contains("question q-1 from w"), "{text}");
        assert!(!text.contains("m-2"), "{text}");
        assert!(!text.contains("secret question text"), "{text}");
        assert!(text.contains("`rlm.state_save`"), "{text}");
        let plain = recap(&events[..1]);
        assert!(!plain.contains("coordination mail") && !plain.contains("rlm.state_save"));
    }

    /// An answer of the coordinator journaled for this worker but never acknowledged
    /// before the stop is named like any other undelivered message; one it read is not.
    #[test]
    fn a_reopened_recap_names_an_answer_never_acknowledged() {
        let answer = |seq: i64, id: &str| {
            event(
                seq,
                None,
                "mail.sent",
                json!({"id": id, "from": "c", "to": "t", "kind": "answer",
                    "replyTo": "q-0", "text": "answer text"}),
            )
        };
        let events = [
            event(1, Some(1), "turn.started", json!({"consigne": "Go"})),
            event(2, Some(1), "turn.finished", json!({})),
            answer(3, "a-1"),
            answer(4, "a-2"),
            event(5, None, "mail.done", json!({"ids": ["a-2"]})),
        ];
        let text = recap(&events);
        assert!(text.contains("answer a-1 from c"), "{text}");
        assert!(!text.contains("a-2"), "{text}");
        assert!(!text.contains("answer text"), "{text}");
    }

    #[test]
    fn stopped_steering_input_never_reappears_as_a_new_instruction() {
        let events = [
            event(1, Some(1), "turn.started", json!({"consigne":"Start"})),
            event(
                2,
                Some(1),
                "turn.steered",
                json!({"text":"kept-note","pendingConfirmation":true}),
            ),
            event(3, Some(1), "turn.steer_confirmed", json!({"messageSeq":2})),
            event(
                4,
                Some(1),
                "turn.steered",
                json!({"text":"cancelled-note","pendingConfirmation":true}),
            ),
            event(5, Some(1), "turn.failed", json!({"error":"stopped"})),
        ];
        let text = recap(&events);
        assert_eq!(text.matches("kept-note").count(), 1);
        assert!(!text.contains("cancelled-note"));
    }

    #[test]
    fn recaps_without_messaging_preserve_legacy_unicode_selection() {
        let events: Vec<_> = (1..=3)
            .map(|n| {
                event(
                    n.into(),
                    Some(n),
                    "turn.started",
                    json!({"consigne":"文".repeat(2000)}),
                )
            })
            .collect();
        let text = recap(&events);
        assert!(text.contains("Turn 3 request"));
        assert!(!text.contains("Turn 2 request"));
        assert!(text.contains("2 earlier turn(s) left out"));
    }

    #[test]
    fn cjk_mail_request_and_answer_keep_the_latest_human_instruction() {
        let mut sent = event(
            1,
            None,
            "mail.sent",
            json!({
                "id":"m-c-1", "from":"c", "kind":"message", "text":"信".repeat(3000)
            }),
        );
        let started = event(
            2,
            Some(1),
            "turn.started",
            json!({
                "consigne":format!("保留人类指令abc{}", "请".repeat(3000)), "mail":["m-c-1"]
            }),
        );
        sent.payload["to"] = json!(started.task_id);
        let events = vec![
            sent,
            started,
            event(
                3,
                Some(1),
                "engine.message",
                json!({"text":"a".repeat(2000)}),
            ),
            event(4, Some(1), "turn.finished", json!({})),
        ];
        let latest = PastTurn {
            n: 1,
            request: capped(text(&events[1].payload, "consigne"), PART_MAX_CHARS),
            mail: capped(
                &crate::harness::mail::historical_mail(&events, &events[1]),
                PART_MAX_CHARS,
            ),
            messaging: String::new(),
            answer: Some("a".repeat(2000)),
            failure: None,
            ended: true,
            interrupted: false,
            pending_at_snapshot: false,
        };
        assert_eq!(latest.render().len(), 13_871);
        // The old mixed character/byte accounting made this latest turn alone
        // exceed 12,000 bytes (the review's 13,871-byte reproduction).
        for text in [
            recap(&events),
            restart_recap(&events),
            fork_recap(&events, "s", "b"),
        ] {
            assert!(text.len() > RECAP_MAX_CHARS);
            assert!(text.chars().count() <= RECAP_MAX_CHARS);
            assert!(text.contains("保留人类指令"));
            assert!(text.contains("Messages from your coordinator"));
            assert!(text.contains(&"a".repeat(2000)));
        }
    }

    #[test]
    fn oversized_latest_turn_trims_agent_content_before_the_human_instruction() {
        let mut turn = PastTurn {
            n: 1,
            request: "保留人类指令".repeat(200),
            mail: "信".repeat(2000),
            messaging: "问题".repeat(1000),
            answer: Some("答".repeat(2000)),
            failure: Some("错".repeat(2000)),
            ended: true,
            interrupted: false,
            pending_at_snapshot: false,
        };
        let budget = 4500;
        let instruction = turn.request.clone();
        let rendered = fit_latest_turn(&mut turn, budget);
        assert!(rendered.chars().count() < budget);
        assert!(rendered.contains(&instruction));
        assert!(turn.mail.is_empty());
        assert!(turn.answer.as_deref().unwrap().is_empty());

        // Exercise selection too: fork history and changed paths leave less room
        // than the latest turn, so dropping that whole turn would lose the request.
        let mut sent = event(
            2,
            None,
            "mail.sent",
            json!({
                "id":"m-c-1", "from":"c", "kind":"message", "text":"信".repeat(2000)
            }),
        );
        let started = event(
            3,
            Some(1),
            "turn.started",
            json!({"consigne":instruction,"mail":["m-c-1"]}),
        );
        sent.payload["to"] = json!(started.task_id);
        let events = vec![
            event(
                1,
                None,
                "task.created",
                json!({"forkedFrom":{"recap":"旧".repeat(4000)}}),
            ),
            sent,
            started,
            event(
                4,
                Some(1),
                "tool.requested",
                json!({"toolId":"t","name":"wait"}),
            ),
            event(
                5,
                Some(1),
                "tool.result",
                json!({"toolId":"t","output":"问题".repeat(1000)}),
            ),
            event(6, Some(1), "mail.read", json!({"ids":["q-w-1"]})),
            event(
                7,
                Some(1),
                "engine.message",
                json!({"text":"答".repeat(2000)}),
            ),
            event(
                8,
                Some(1),
                "turn.failed",
                json!({"error":"错".repeat(2000)}),
            ),
            event(
                9,
                Some(1),
                "checkpoint.created",
                json!({"changes":[{"status":"M","path":"文".repeat(2900)}]}),
            ),
        ];
        for text in [recap(&events), restart_recap(&events)] {
            assert!(text.chars().count() <= RECAP_MAX_CHARS);
            assert!(
                text.contains(&instruction),
                "latest human instruction was dropped"
            );
        }
    }

    #[test]
    fn acknowledged_questions_and_answers_survive_a_standard_recap() {
        for name in ["wait", "ask_coordinator"] {
            let events = vec![
                event(1, Some(1), "turn.started", json!({"consigne":"Continue"})),
                event(
                    2,
                    Some(1),
                    "tool.requested",
                    json!({"toolId":"t", "name":name}),
                ),
                event(
                    3,
                    Some(1),
                    "tool.result",
                    json!({"toolId":"t", "output":"Which format? JSON."}),
                ),
                event(
                    4,
                    Some(1),
                    if name == "wait" {
                        "mail.read"
                    } else {
                        "mail.done"
                    },
                    json!({"ids":["q-w-1"]}),
                ),
                event(5, Some(1), "turn.failed", json!({"error":"engine crashed"})),
            ];
            for text in [
                recap(&events),
                restart_recap(&events),
                fork_recap(&events, "s", "b"),
            ] {
                assert!(text.contains("Which format? JSON."), "{text}");
                assert!(text.contains(name), "{text}");
            }
            assert!(
                !restart_recap(&events[..3]).contains("Which format?"),
                "unacknowledged tool results keep legacy recap behavior"
            );
        }
    }

    #[test]
    fn mail_and_human_consigne_have_independent_recap_budgets() {
        let mut sent = event(
            1,
            None,
            "mail.sent",
            json!({
                "id":"m-c-1", "from":"c", "kind":"message", "text":"Mail ".repeat(2000)
            }),
        );
        let started = event(
            2,
            Some(1),
            "turn.started",
            json!({
                "consigne":"Preserve the human instruction: été".repeat(100), "mail":["m-c-1"]
            }),
        );
        sent.payload["to"] = json!(started.task_id);
        let events = vec![sent, started, event(3, Some(1), "turn.finished", json!({}))];
        for text in [
            recap(&events),
            restart_recap(&events),
            fork_recap(&events, "source", "base"),
        ] {
            assert!(text.contains("Messages from your coordinator"), "{text}");
            assert!(
                text.contains("Preserve the human instruction: été"),
                "{text}"
            );
            assert_eq!(
                text.matches("[…]").count(),
                2,
                "each part is capped separately"
            );
            assert!(text.chars().count() < RECAP_MAX_CHARS);
        }
    }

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
        assert!(recap.contains("Turn 2 was cut off when orcharness stopped"));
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

    /// The engine a session switched to reads both engines' names, the turns and the
    /// answers of the one before, and the kernel kept; a long history stays within the
    /// recap's budget, its oldest turns left out and said.
    #[test]
    fn a_switched_recap_names_both_engines_and_stays_bounded() {
        let events = [
            event(
                1,
                Some(1),
                "turn.started",
                json!({ "consigne": "Write hello.txt" }),
            ),
            event(
                2,
                Some(1),
                "engine.message",
                json!({ "text": "hello.txt written" }),
            ),
            event(3, Some(1), "turn.finished", json!({})),
        ];
        let text = switched_recap(&events, "Claude Code", "Codex");
        assert!(text.contains("from Claude Code to you (Codex)"), "{text}");
        assert!(text.contains("Turn 1 request:\nWrite hello.txt"), "{text}");
        assert!(text.contains("hello.txt written"), "{text}");
        assert!(text.contains("kernel was not restarted"), "{text}");

        let long = "y".repeat(PART_MAX_CHARS * 3);
        let mut events = Vec::new();
        for n in 1..=30u32 {
            let seq = i64::from(n) * 3;
            events.push(event(
                seq,
                Some(n),
                "turn.started",
                json!({ "consigne": long }),
            ));
            events.push(event(
                seq + 1,
                Some(n),
                "engine.message",
                json!({ "text": long }),
            ));
            events.push(event(seq + 2, Some(n), "turn.finished", json!({})));
        }
        let text = switched_recap(&events, "Codex", "Claude Code");
        assert!(text.len() <= RECAP_MAX_CHARS, "{}", text.len());
        assert!(text.contains("Turn 30 request"), "the newest turn is kept");
        assert!(
            !text.contains("Turn 1 request"),
            "the oldest turn is left out"
        );
        assert!(text.contains("earlier turn(s) left out"), "{text}");
        assert!(text.contains("[…]"), "a long part is cut and says so");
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
