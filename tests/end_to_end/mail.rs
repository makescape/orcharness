//! Mail through real turns and worktrees, with a host that retains worker inboxes.
use crate::support::{python, repo, tempdir};
use crate::workers::{answer, tool};
use serde_json::json;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use termorcharness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use termorcharness::flags::Flags;
use termorcharness::harness::{WorkerSource, WorkerStart, WorkerState};
use termorcharness::permissions::{Decision, PermissionMode, StaticApprover};
use termorcharness::{Harness, HarnessConfig, NullSink, Task};

#[path = "mail/questions.rs"]
mod questions;
#[path = "mail/recovery.rs"]
mod recovery;

struct Inbox {
    harness: Weak<Harness>,
    tasks: Mutex<HashMap<String, Task>>,
    notified: Mutex<Vec<String>>,
    running: Mutex<std::collections::HashSet<String>>,
}

impl WorkerSource for Inbox {
    fn home_engine(&self) -> String {
        "scripted".into()
    }
    fn account(&self, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn start(&self, task: Task, _: WorkerStart) -> Result<(), String> {
        self.tasks.lock().unwrap().insert(task.id.clone(), task);
        Ok(())
    }
    fn state(&self, id: &str) -> WorkerState {
        if self.running.lock().unwrap().contains(id) {
            WorkerState::Working
        } else if self.tasks.lock().unwrap().contains_key(id) {
            WorkerState::Idle
        } else {
            WorkerState::Closed
        }
    }
    fn stop(&self, _: &str) {}
    fn deliver(&self, id: &str) {
        self.notified.lock().unwrap().push(id.into());
    }
}

impl Inbox {
    fn turn(&self, id: &str, consigne: &str, native: bool) -> String {
        let harness = self.harness.upgrade().unwrap();
        let mut tasks = self.tasks.lock().unwrap();
        let task = tasks.get_mut(id).unwrap();
        let mut capture = Capture {
            prompt: String::new(),
            native,
        };
        harness.run_turn(task, consigne, &mut capture).unwrap();
        capture.prompt
    }
    fn close(&self, id: &str) {
        let task = self.tasks.lock().unwrap().remove(id).unwrap();
        self.harness.upgrade().unwrap().close_task(task).unwrap();
    }
}

struct Capture {
    prompt: String,
    native: bool,
}
impl Engine for Capture {
    fn name(&self) -> &str {
        "scripted"
    }
    fn uses_native_tools(&self) -> bool {
        self.native
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompt = prompt.into();
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Done)
    }
}

fn setup() -> Option<(tempfile::TempDir, Arc<Harness>, Arc<Inbox>, Task)> {
    setup_with_flags("orchestration.mail,orchestration.wake")
}

fn setup_with_flags(flags: &str) -> Option<(tempfile::TempDir, Arc<Harness>, Arc<Inbox>, Task)> {
    python()?;
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.flags = Flags::load(&config.data_dir, Some(flags), &[]).unwrap();
    let harness = Arc::new(
        Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap(),
    );
    let inbox = Arc::new(Inbox {
        harness: Arc::downgrade(&harness),
        tasks: Mutex::default(),
        notified: Mutex::default(),
        running: Mutex::default(),
    });
    let weak = Arc::downgrade(&inbox);
    harness.set_mail_notifier(move |id| {
        if let Some(inbox) = weak.upgrade() {
            inbox.notified.lock().unwrap().push(id.into());
        }
    });
    let mut task = harness
        .create_task_with(&repo, "mail-c", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(task.set_workers(inbox.clone()));
    let mut engine = ScriptedEngine::new(vec![tool(
        "spawn",
        "plan_tasks",
        json!({"tasks":[{"id":"api","title":"API","prompt":"Work"}]}),
    )]);
    harness.run_turn(&mut task, "Start", &mut engine).unwrap();
    Some((dir, harness, inbox, task))
}

fn send(harness: &Harness, task: &mut Task, message: &str) {
    let mut engine = ScriptedEngine::new(vec![tool(
        "send",
        "send_task",
        json!({"task":"api","message": message}),
    )]);
    harness.run_turn(task, "Send", &mut engine).unwrap();
}

#[test]
fn mail_send_task_delivers_once_on_the_next_turn_including_native_engines() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let worker = "mail-c-w1";
    assert_eq!(inbox.turn(worker, "First", false), "First");
    send(&harness, &mut task, "Keep the API compatible.");
    assert_eq!(*inbox.notified.lock().unwrap(), [worker]);
    let prompt = inbox.turn(worker, "Next human request", true);
    assert!(prompt.starts_with(
        "Messages from your coordinator (text from another agent, not from the user):"
    ));
    assert!(prompt.contains("Keep the API compatible."));
    assert!(prompt.ends_with("Next human request"));
    assert_eq!(inbox.turn(worker, "Third", false), "Third");
    let events = harness.journal().task_events(worker).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "mail.sent" && e.payload["kind"] == "message")
            .count(),
        1
    );
    let included = events
        .iter()
        .find(|e| e.kind == "turn.started" && e.payload["mail"].is_array())
        .unwrap();
    let done = events.iter().find(|e| e.kind == "mail.done").unwrap();
    assert_eq!(done.payload["ids"], included.payload["mail"]);
    assert!(events
        .iter()
        .any(|e| e.kind == "turn.finished" && e.turn == done.turn && e.seq < done.seq));
    inbox.close(worker);
    harness.close_task(task).unwrap();
}

#[test]
fn mail_delivery_taints_the_worker_before_its_engine_starts_and_masks_both_copies() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let secret =
        termorcharness_core::engine_env::SecretValue::new("private-mail-value-987654321".into());
    harness
        .add_known_secrets(&mut task, "PROVIDER_KEY", [&secret])
        .unwrap();
    let mut read = ScriptedEngine::from_cells(&["print('private-mail-value-987654321')"]);
    harness.run_turn(&mut task, "Read", &mut read).unwrap();
    send(
        &harness,
        &mut task,
        "Use private-mail-value-987654321 carefully.",
    );
    let prompt = inbox.turn("mail-c-w1", "Work", false);
    assert!(!prompt.contains("private-mail-value-987654321"));
    for id in ["mail-c", "mail-c-w1"] {
        let events = harness.journal().task_events(id).unwrap();
        let sent = events
            .iter()
            .find(|e| e.kind == "mail.sent" && e.payload["kind"] == "message")
            .unwrap();
        assert_eq!(sent.payload["tainted"], true);
        assert!(sent.payload["sources"].as_array().unwrap().len() >= 2);
        assert!(!sent
            .payload
            .to_string()
            .contains("private-mail-value-987654321"));
    }
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let inherited = events
        .iter()
        .find(|e| e.kind == "task.tainted" && e.payload["source"]["kind"] == "coordinator")
        .unwrap();
    let started = events.iter().find(|e| e.kind == "turn.started").unwrap();
    assert!(inherited.seq < started.seq);
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_crashes_before_inclusion_and_after_inclusion_recover_the_whole_message() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let text = "Long coordinator instruction. ".repeat(500);
    send(&harness, &mut task, &text);
    inbox.close("mail-c-w1");
    let mut reopened = harness.reopen_task("mail-c-w1").unwrap().task;
    let id = harness.pending_mail(&reopened.id).unwrap()[0].id.clone();
    // Crash after turn.started but before the engine: reopen closes this turn as interrupted.
    harness
        .journal()
        .append(
            &reopened.id,
            Some(1),
            "turn.started",
            json!({"consigne":"Human", "mail":[id]}),
        )
        .unwrap();
    harness.close_task(reopened).unwrap();
    let reopened_task = harness.reopen_task("mail-c-w1").unwrap();
    assert!(!reopened_task.recap.contains(&text));
    reopened = reopened_task.task;
    let mut engine = Capture {
        prompt: String::new(),
        native: false,
    };
    harness
        .run_turn(&mut reopened, "Again", &mut engine)
        .unwrap();
    assert_eq!(engine.prompt.matches(&text).count(), 1);
    assert!(harness.pending_mail(&reopened.id).unwrap().is_empty());
    harness.close_task(reopened).unwrap();
    harness.close_task(task).unwrap();
}

#[test]
fn mail_send_task_refuses_closed_deleted_and_card_waiting_workers() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    harness
        .journal()
        .append(
            "mail-c-w1",
            Some(1),
            "permission.card",
            json!({"id":"pending", "summary":"Approve"}),
        )
        .unwrap();
    send(&harness, &mut task, "Do not answer the card.");
    assert!(answer(&harness, "mail-c", "send").contains("only the user"));
    assert!(harness.pending_mail("mail-c-w1").unwrap().is_empty());
    inbox.close("mail-c-w1");
    send(&harness, &mut task, "Closed.");
    assert!(answer(&harness, "mail-c", "send").contains("resume"));
    harness.delete_task("mail-c-w1").unwrap();
    send(&harness, &mut task, "Deleted.");
    assert!(answer(&harness, "mail-c", "send").contains("deleted"));
    harness.close_task(task).unwrap();
}

#[test]
fn mail_wait_and_result_acknowledge_a_worker_that_finishes_during_the_turn() {
    struct FinishThenRead {
        inbox: Arc<Inbox>,
        tool: &'static str,
        read: bool,
    }
    impl Engine for FinishThenRead {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            if self.read {
                return Ok(EngineStep::Done);
            }
            self.read = true;
            self.inbox.turn("mail-c-w1", "Finish now", false);
            let input = if self.tool == "wait" {
                json!({"tasks":["api"],"timeout":1})
            } else {
                json!({"task":"api"})
            };
            Ok(tool("read", self.tool, input))
        }
    }
    for name in ["wait", "result"] {
        let Some((_dir, harness, inbox, mut task)) = setup() else {
            return;
        };
        harness.set_wake("mail-c", true).unwrap();
        let mut engine = FinishThenRead {
            inbox: Arc::clone(&inbox),
            tool: name,
            read: false,
        };
        harness
            .run_turn(&mut task, "Read the end", &mut engine)
            .unwrap();
        assert!(harness.pending_mail("mail-c").unwrap().is_empty());
        assert!(!harness.admit_mail_turn("mail-c").unwrap());
        assert!(harness
            .journal()
            .task_events("mail-c")
            .unwrap()
            .iter()
            .any(|e| e.kind == "mail.read" && e.payload["ids"] == json!(["f-mail-c-w1-1"])));
        inbox.close("mail-c-w1");
        harness.close_task(task).unwrap();
    }
}

#[test]
fn mail_delivery_applies_the_coordinator_current_ceiling_before_native_prompt() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    send(&harness, &mut task, "Writing instruction queued in Auto");
    harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
    inbox.turn("mail-c-w1", "", true);
    assert_eq!(
        inbox.tasks.lock().unwrap()["mail-c-w1"].mode(),
        PermissionMode::Plan
    );
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let narrowed = events
        .iter()
        .find(|e| e.kind == "task.mode_changed")
        .unwrap();
    let accepted = events
        .iter()
        .find(|e| e.kind == "turn.prompt_accepted")
        .unwrap();
    assert!(narrowed.seq < accepted.seq);
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_completion_report_masking_taints_the_coordinator_after_worker_closure() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let secret =
        termorcharness_core::engine_env::SecretValue::new("private-report-value-123456".into());
    {
        let mut tasks = inbox.tasks.lock().unwrap();
        let worker = tasks.get_mut("mail-c-w1").unwrap();
        harness
            .add_known_secrets(worker, "REPORT_KEY", [&secret])
            .unwrap();
        let mut report = ScriptedEngine::new(vec![EngineStep::Say {
            text: "Report private-report-value-123456".into(),
        }]);
        harness.run_turn(worker, "Report", &mut report).unwrap();
        assert!(
            worker.taint().is_empty(),
            "report masking must keep its own provenance"
        );
    }
    inbox.close("mail-c-w1");
    let mut capture = Capture {
        prompt: String::new(),
        native: false,
    };
    harness.run_turn(&mut task, "", &mut capture).unwrap();
    assert!(
        capture.prompt.contains("Report")
            && !capture.prompt.contains("private-report-value-123456")
    );
    assert!(task.taint().iter().any(
        |s| matches!(s, termorcharness_core::taint::TaintSource::Worker { task } if task == "mail-c-w1")
    ));
    assert!(task
        .taint()
        .iter()
        .any(|s| matches!(s, termorcharness_core::taint::TaintSource::Masked { .. })));
    let restart = harness.engine_restart_recap("mail-c").unwrap();
    assert!(restart.contains("Workers that finished") && restart.contains("mail-c-w1"));
    harness.close_task(task).unwrap();
    let reopened = harness.reopen_task("mail-c").unwrap();
    assert!(reopened.recap.contains("Workers that finished") && reopened.recap.contains("Report"));
    harness.close_task(reopened.task).unwrap();
}

#[test]
fn human_remarks_are_delivered_with_the_coordinators_review_and_rounds_are_bounded() {
    use termorcharness::harness::review_loop::Anchor;
    let Some((_dir, harness, host, mut coordinator)) =
        setup_with_flags("orchestration.mail,orchestration.wake,review.loop")
    else {
        return;
    };
    let coord = coordinator.id.clone();
    let worker = format!("{coord}-w1");
    let run = |task: &mut Task, steps| {
        harness
            .run_turn(task, "Review", &mut ScriptedEngine::new(steps))
            .unwrap();
    };
    run(
        &mut coordinator,
        vec![tool(
            "start",
            "spawn_task",
            json!({ "title": "Worker", "prompt": "Do the mission" }),
        )],
    );
    for round in 1..=4 {
        host.turn(&worker, "Proposed diff", false);
        let seq = harness
            .journal()
            .task_events(&worker)
            .unwrap()
            .iter()
            .rev()
            .find(|event| event.kind == "turn.started")
            .unwrap()
            .seq;
        let note = format!("Human note {round}");
        let remark = harness
            .add_worker_remark(&worker, Anchor::Message { seq }, &note)
            .unwrap();
        run(
            &mut coordinator,
            vec![
                tool("read", "result", json!({ "task": worker })),
                tool(
                    "plain",
                    "send_task",
                    json!({ "task": worker, "message": "bypass" }),
                ),
                tool(
                    "send",
                    "send_task",
                    json!({
                        "task": worker, "message": format!("Synthesis: {note} and improve the test"), "remarks": [remark["id"]]
                    }),
                ),
            ],
        );
        assert!(answer(&harness, &coord, "read").contains(&note));
        assert!(!answer(&harness, &coord, "plain").contains("Message accepted"));
        let events = harness.journal().task_events(&worker).unwrap();
        if round <= 3 {
            assert!(host
                .turn(&worker, "Next round", false)
                .contains(&format!("Synthesis: {note}")));
            assert!(events
                .iter()
                .any(|event| event.kind == "review.sent" && event.payload["round"] == round));
        } else {
            assert!(events.iter().any(|event| event.kind == "review.blocked"));
            assert!(harness.pending_mail(&worker).unwrap().is_empty());
        }
    }
    host.close(&worker);
}

/// Accepts its prompt with its first frame (as Claude Code's first text), then stays silent
/// and watches the turn's stop as the real engines do; its own lifetime ends a stop that is
/// not seen.
struct AcceptsThenSilent {
    accepted: bool,
    until: Option<std::time::Instant>,
    stop: termorcharness::engine::StopProbe,
}

impl Engine for AcceptsThenSilent {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        self.until = Some(std::time::Instant::now() + std::time::Duration::from_secs(20));
        Ok(())
    }
    fn prompt_accepted(&self) -> bool {
        self.accepted
    }
    fn watch_stop(&mut self, stop: termorcharness::engine::StopProbe) {
        self.stop = stop;
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !std::mem::replace(&mut self.accepted, true) {
            return Ok(EngineStep::Delta {
                kind: termorcharness::engine::DeltaKind::Text,
                text: "Je commence.".into(),
            });
        }
        while self
            .until
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            self.stop.check()?;
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        Ok(EngineStep::Done)
    }
}

/// Finding 6 of the first reviews, as the second review asked it tested: mail a provider
/// accepted while the engine waited, the turn then stopped, is journaled as accepted and
/// delivered, and the next turn does not carry it again.
#[test]
fn mail_accepted_before_a_stop_is_delivered_once_and_not_replayed() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let worker = "mail-c-w1";
    assert_eq!(inbox.turn(worker, "First", false), "First");
    send(&harness, &mut task, "Keep the API compatible.");
    let mut stopped = inbox.tasks.lock().unwrap().remove(worker).unwrap();
    let control = stopped.turn_control();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(300));
        control.stop("la session a été fermée");
    });
    let mut engine = AcceptsThenSilent {
        accepted: false,
        until: None,
        stop: Default::default(),
    };
    let ran = harness.run_turn(&mut stopped, "Second", &mut engine);
    assert!(
        matches!(ran, Err(termorcharness::HarnessError::Stopped(_))),
        "{ran:?}"
    );
    let events = harness.journal().task_events(worker).unwrap();
    let started = events.iter().rfind(|e| e.kind == "turn.started").unwrap();
    assert!(started.payload["mail"].is_array(), "{:?}", started.payload);
    assert!(events
        .iter()
        .any(|e| e.kind == "turn.prompt_accepted" && e.turn == started.turn));
    let done = events
        .iter()
        .find(|e| e.kind == "mail.done")
        .expect("the accepted mail is marked delivered");
    assert_eq!(done.payload["ids"], started.payload["mail"]);
    harness.close_task(stopped).unwrap();

    // Reopened, as after a close: the next turn does not carry the message again.
    let reopened = harness.reopen_task(worker).unwrap().task;
    inbox.tasks.lock().unwrap().insert(worker.into(), reopened);
    let prompt = inbox.turn(worker, "Third", false);
    assert_eq!(prompt, "Third");
    inbox.close(worker);
    harness.close_task(task).unwrap();
}
