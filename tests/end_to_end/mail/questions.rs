//! Questions through the task loop, real engine places and a scripted worker host.
use super::*;
use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use termorcharness::harness::TurnControl;

fn until(mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "scripted question test timed out"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct ContinueWithAnswer {
    steps: VecDeque<EngineStep>,
    harness: Weak<Harness>,
    worker: String,
    mode: PermissionMode,
}
impl Engine for ContinueWithAnswer {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }
    fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
        self.mode = mode;
        Ok(())
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if last.is_some() {
            let events = self
                .harness
                .upgrade()
                .unwrap()
                .journal()
                .task_events(&self.worker)
                .unwrap();
            let current = events.iter().rev().find(|e| e.kind == "task.mode_changed");
            if let Some(current) = current {
                assert_eq!(
                    serde_json::to_value(self.mode).unwrap(),
                    current.payload["to"],
                    "engine resumed in the old mode"
                );
            }
        }
        assert!(
            self.harness
                .upgrade()
                .unwrap()
                .engine_places()
                .iter()
                .any(|p| p.running.contains(&self.worker)),
            "worker resumed its engine without a place"
        );
        if let Some(step) = self.steps.pop_front() {
            return Ok(step);
        }
        Ok(match last {
            Some(ToolResult::Completed { output, .. }) => EngineStep::Say {
                text: format!("Continued with: {}", output["stdout"]),
            },
            _ => EngineStep::Done,
        })
    }
}

struct Running {
    control: TurnControl,
    done: mpsc::Receiver<(Task, Result<(), String>)>,
    thread: std::thread::JoinHandle<()>,
}

fn start(inbox: &Arc<Inbox>, id: &str, count: usize, timeout: u64) -> Running {
    let mut task = inbox.tasks.lock().unwrap().remove(id).unwrap();
    inbox.running.lock().unwrap().insert(id.into());
    let control = task.turn_control();
    let harness = inbox.harness.upgrade().unwrap();
    let (tx, done) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        let steps = (0..count)
            .map(|n| {
                tool(
                    &format!("ask-{n}"),
                    "ask_coordinator",
                    json!({"question": format!("Which format {n}?"), "timeoutSecs": timeout}),
                )
            })
            .collect();
        let mut engine = ContinueWithAnswer {
            steps,
            harness: Arc::downgrade(&harness),
            worker: task.id.clone(),
            mode: task.mode(),
        };
        let result = harness
            .run_turn(&mut task, "Ask then continue", &mut engine)
            .map(|_| ())
            .map_err(|e| e.to_string());
        tx.send((task, result)).unwrap();
    });
    Running {
        control,
        done,
        thread,
    }
}

fn finish(inbox: &Inbox, id: &str, run: Running) -> Result<(), String> {
    let (task, result) = run
        .done
        .recv_timeout(Duration::from_secs(15))
        .expect("worker did not finish (engine place deadlock)");
    run.thread.join().unwrap();
    inbox.running.lock().unwrap().remove(id);
    inbox.tasks.lock().unwrap().insert(id.into(), task);
    result
}

fn open(harness: &Harness) -> usize {
    harness
        .pending_mail("mail-c")
        .unwrap()
        .iter()
        .filter(|m| m.kind == "question")
        .count()
}

fn respond(harness: &Harness, task: &mut Task, target: &str, text: &str) {
    let mut engine = ScriptedEngine::new(vec![tool(
        "answer",
        "answer",
        json!({"task": target, "text": text}),
    )]);
    harness
        .run_turn(task, "Answer the question", &mut engine)
        .unwrap();
}

#[test]
fn mail_question_answer_continues_with_the_answer_and_never_redelivers_it() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let secret =
        termorcharness_core::engine_env::SecretValue::new("private-answer-value-123456".into());
    harness
        .add_known_secrets(&mut task, "ANSWER_KEY", [&secret])
        .unwrap();
    let run = start(&inbox, "mail-c-w1", 1, 5);
    until(|| open(&harness) == 1);
    until(|| {
        inbox
            .notified
            .lock()
            .unwrap()
            .iter()
            .any(|id| id == "mail-c")
    });
    respond(
        &harness,
        &mut task,
        "api",
        "Use JSON; private-answer-value-123456.",
    );
    finish(&inbox, "mail-c-w1", run).unwrap();
    let result = answer(&harness, "mail-c-w1", "ask-0");
    assert!(result.contains("Use JSON"), "{result}");
    assert!(!result.contains("private-answer-value-123456"));
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let reply = events
        .iter()
        .find(|e| e.kind == "mail.sent" && e.payload["kind"] == "answer")
        .unwrap();
    assert!(reply.payload["replyTo"]
        .as_str()
        .unwrap()
        .starts_with("q-mail-c-w1-"));
    assert_eq!(reply.payload["tainted"], true);
    let taint = events
        .iter()
        .find(|e| e.kind == "task.tainted" && e.payload["source"]["kind"] == "coordinator")
        .unwrap();
    let continued = events
        .iter()
        .find(|e| {
            e.kind == "engine.message"
                && e.payload["text"]
                    .as_str()
                    .is_some_and(|s| s.contains("Continued with:"))
        })
        .unwrap();
    assert!(taint.seq < continued.seq);
    assert!(events
        .iter()
        .any(|e| e.kind == "mail.done" && e.payload["ids"] == json!([reply.payload["id"]])));
    respond(&harness, &mut task, "api", "Duplicate answer");
    assert!(answer(&harness, "mail-c", "answer").contains("no open question"));
    assert_eq!(inbox.turn("mail-c-w1", "Next turn", false), "Next turn");
    assert_eq!(open(&harness), 0);
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_question_timeout_returns_no_answer_restores_the_place_and_refuses_a_late_answer() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    harness.set_engine_limit("scripted", Some(1)).unwrap();
    let run = start(&inbox, "mail-c-w1", 1, 1);
    until(|| open(&harness) == 1 && harness.engine_places()[0].running.is_empty());
    assert!(
        harness.engine_places()[0].running.is_empty(),
        "question must lend its place"
    );
    finish(&inbox, "mail-c-w1", run).unwrap();
    assert!(answer(&harness, "mail-c-w1", "ask-0").contains("no answer"));
    assert!(harness.engine_places()[0].running.is_empty());
    respond(&harness, &mut task, "api", "Too late");
    assert!(answer(&harness, "mail-c", "answer").contains("no open question"));
    assert!(harness
        .journal()
        .task_events("mail-c")
        .unwrap()
        .iter()
        .any(|e| e.kind == "mail.expired"));
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_question_one_place_two_workers_and_coordinator_wait_never_deadlock() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let mut spawn = ScriptedEngine::new(vec![tool(
        "spawn-two",
        "spawn_task",
        json!({"title":"Second", "prompt":"Work"}),
    )]);
    harness
        .run_turn(&mut task, "Second worker", &mut spawn)
        .unwrap();
    harness.set_engine_limit("scripted", Some(1)).unwrap();
    // Start both while the coordinator holds the only place; wait must lend it.
    let secret = termorcharness_core::engine_env::SecretValue::new("Which format".into());
    harness
        .add_known_secrets(
            inbox.tasks.lock().unwrap().get_mut("mail-c-w1").unwrap(),
            "QUESTION_KEY",
            [&secret],
        )
        .unwrap();
    struct Coordinator {
        inbox: Arc<Inbox>,
        runs: Vec<Running>,
        step: usize,
    }
    impl Engine for Coordinator {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            let step = self.step;
            self.step += 1;
            Ok(match step {
                0 => {
                    self.runs.push(start(&self.inbox, "mail-c-w1", 1, 60));
                    let harness = self.inbox.harness.upgrade().unwrap();
                    until(|| {
                        harness.engine_places()[0]
                            .queued
                            .iter()
                            .any(|q| q.task == "mail-c-w1")
                    });
                    self.runs.push(start(&self.inbox, "mail-c-w2", 1, 60));
                    tool("wait-question", "wait", json!({"timeout":60}))
                }
                1 => {
                    let Some(ToolResult::Completed { output, .. }) = last else {
                        panic!("wait gave no result")
                    };
                    assert!(output["stdout"].as_str().unwrap().contains("question"));
                    let question = output["stdout"]
                        .as_str()
                        .unwrap()
                        .lines()
                        .find(|line| line.starts_with("- mail-c-w1: question"))
                        .unwrap();
                    assert!(!question.contains("Which format"));
                    assert!(self
                        .inbox
                        .harness
                        .upgrade()
                        .unwrap()
                        .journal()
                        .task_events("mail-c")
                        .unwrap()
                        .iter()
                        .any(
                            |e| e.kind == "task.tainted" && e.payload["source"]["kind"] == "worker"
                        ));
                    tool("answer-one", "answer", json!({"task":"api", "text":"JSON"}))
                }
                2 => tool("wait-second", "wait", json!({"timeout":60})),
                3 => tool(
                    "answer-two",
                    "answer",
                    json!({"task":"mail-c-w2", "text":"YAML"}),
                ),
                _ => EngineStep::Done,
            })
        }
    }
    let mut engine = Coordinator {
        inbox: Arc::clone(&inbox),
        runs: Vec::new(),
        step: 0,
    };
    harness
        .run_turn(&mut task, "Coordinate questions", &mut engine)
        .unwrap();
    for (id, run) in ["mail-c-w1", "mail-c-w2"].into_iter().zip(engine.runs) {
        finish(&inbox, id, run).unwrap();
        assert!(
            answer(&harness, id, "ask-0").contains(if id.ends_with('1') { "JSON" } else { "YAML" })
        );
        inbox.close(id);
    }
    assert!(harness.engine_places()[0].running.is_empty());
    harness.close_task(task).unwrap();
}

#[test]
fn mail_question_interruption_and_stop_cancel_immediately_and_refuse_late_answers() {
    for stop in [false, true] {
        let Some((_dir, harness, inbox, mut task)) = setup() else {
            return;
        };
        let run = start(&inbox, "mail-c-w1", 1, 30);
        until(|| open(&harness) == 1);
        let now = Instant::now();
        if stop {
            run.control.stop("stopped by test");
        } else {
            run.control.interrupt();
        }
        assert!(finish(&inbox, "mail-c-w1", run)
            .unwrap_err()
            .contains("interrompue"));
        assert!(now.elapsed() < Duration::from_secs(2));
        assert!(harness
            .journal()
            .task_events("mail-c")
            .unwrap()
            .iter()
            .any(|e| e.kind == "mail.cancelled"));
        respond(&harness, &mut task, "api", "Too late");
        assert!(answer(&harness, "mail-c", "answer").contains("no open question"));
        inbox.close("mail-c-w1");
        harness.close_task(task).unwrap();
    }
}

#[test]
fn mail_question_fourth_is_refused_and_card_ids_never_answer_permissions() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    harness
        .journal()
        .append(
            "mail-c-w1",
            Some(1),
            "permission.card",
            json!({"id":"api", "summary":"Human only"}),
        )
        .unwrap();
    let run = start(&inbox, "mail-c-w1", 4, 5);
    until(|| open(&harness) == 1);
    respond(&harness, &mut task, "api", "Cannot answer a card id");
    assert!(answer(&harness, "mail-c", "answer").contains("card ids are refused"));
    assert_eq!(
        open(&harness),
        0,
        "notified question stays answerable without redelivery"
    );
    for n in 0..3 {
        if n > 0 {
            until(|| open(&harness) == 1);
        }
        respond(&harness, &mut task, "mail-c-w1", "JSON");
        assert!(answer(&harness, "mail-c", "answer").contains("Answer accepted"));
    }
    finish(&inbox, "mail-c-w1", run).unwrap();
    assert!(answer(&harness, "mail-c-w1", "ask-3")
        .contains("end your turn with the question for the user"));
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "mail.sent" && e.payload["kind"] == "question")
            .count(),
        3
    );
    assert!(!events
        .iter()
        .any(|e| e.kind == "permission.decided" && e.payload["cardId"] == "api"));
    let next_turn = start(&inbox, "mail-c-w1", 1, 5);
    until(|| open(&harness) == 1);
    respond(&harness, &mut task, "mail-c-w1", "New turn, new allowance");
    finish(&inbox, "mail-c-w1", next_turn).unwrap();
    assert!(answer(&harness, "mail-c-w1", "ask-0").contains("New turn, new allowance"));
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_question_handback_has_a_named_timeout_when_another_turn_keeps_the_place() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    harness.set_engine_limit("scripted", Some(1)).unwrap();
    let run = start(&inbox, "mail-c-w1", 1, 1);
    until(|| open(&harness) == 1);
    let release = Arc::new(AtomicBool::new(false));
    let entered = Arc::new(AtomicBool::new(false));
    struct Hold {
        entered: Arc<AtomicBool>,
        release: Arc<AtomicBool>,
    }
    impl Engine for Hold {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.entered.store(true, Ordering::SeqCst);
            until(|| self.release.load(Ordering::SeqCst));
            Ok(EngineStep::Done)
        }
    }
    let coordinator = {
        let harness = Arc::clone(&harness);
        let release = Arc::clone(&release);
        let entered = Arc::clone(&entered);
        std::thread::spawn(move || {
            let result =
                harness.run_turn(&mut task, "Keep the place", &mut Hold { entered, release });
            (task, result)
        })
    };
    until(|| entered.load(Ordering::SeqCst));
    let result = finish(&inbox, "mail-c-w1", run);
    release.store(true, Ordering::SeqCst);
    let (task, coordinator_result) = coordinator.join().unwrap();
    coordinator_result.unwrap();
    assert!(result.unwrap_err().contains("mail_place_timeout"));
    assert!(answer(&harness, "mail-c-w1", "ask-0").contains("mail_place_timeout"));
    assert!(harness.engine_places()[0].queued.is_empty());
    assert!(harness.engine_places()[0].running.is_empty());
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_answer_narrows_an_auto_worker_to_the_current_coordinator_plan_mode() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let run = start(&inbox, "mail-c-w1", 1, 5);
    until(|| open(&harness) == 1);
    harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
    respond(&harness, &mut task, "api", "Write the implementation now");
    finish(&inbox, "mail-c-w1", run).unwrap();
    assert_eq!(
        inbox.tasks.lock().unwrap()["mail-c-w1"].mode(),
        PermissionMode::Plan
    );
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let narrowed = events
        .iter()
        .find(|e| e.kind == "task.mode_changed")
        .unwrap();
    assert_eq!(narrowed.payload["from"], "auto");
    assert_eq!(narrowed.payload["to"], "plan");
    let continued = events.iter().find(|e| e.kind == "engine.message").unwrap();
    assert!(narrowed.seq < continued.seq);
    // A later wider coordinator mode cannot undo a worker's ceiling.
    harness.set_mode(&mut task, PermissionMode::Auto).unwrap();
    send(&harness, &mut task, "Still only plan");
    inbox.turn("mail-c-w1", "", false);
    assert_eq!(
        inbox.tasks.lock().unwrap()["mail-c-w1"].mode(),
        PermissionMode::Plan
    );
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_answer_taint_survives_a_crash_before_tool_output_and_acknowledgement() {
    let Some((dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let secret =
        termorcharness_core::engine_env::SecretValue::new("private-answer-value-123456".into());
    harness
        .add_known_secrets(&mut task, "ANSWER_KEY", [&secret])
        .unwrap();
    let run = start(&inbox, "mail-c-w1", 1, 5);
    until(|| open(&harness) == 1);
    respond(
        &harness,
        &mut task,
        "api",
        "Use private-answer-value-123456",
    );
    finish(&inbox, "mail-c-w1", run).unwrap();
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    let last_taint = events
        .iter()
        .filter(|e| e.kind == "task.tainted")
        .map(|e| e.seq)
        .max()
        .unwrap();
    let output = events
        .iter()
        .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "ask-0")
        .unwrap();
    let acknowledgement = events.iter().find(|e| e.kind == "mail.done").unwrap();
    assert!(last_taint < output.seq && output.seq < acknowledgement.seq);
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
    // As in plan_combine: retain exactly the durable prefix before replayable output.
    let db = rusqlite::Connection::open(dir.path().join("data/journal.sqlite3")).unwrap();
    db.execute("DELETE FROM events_fts WHERE rowid > ?1", [last_taint])
        .unwrap();
    db.execute("DELETE FROM events WHERE seq > ?1", [last_taint])
        .unwrap();
    drop(db);
    drop(inbox);
    drop(harness);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.flags = Flags::load(
        &config.data_dir,
        Some("orchestration.mail,orchestration.wake"),
        &[],
    )
    .unwrap();
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let reopened = harness.reopen_task("mail-c-w1").unwrap();
    assert!(reopened.task.taint().iter().any(
        |s| matches!(s, termorcharness_core::taint::TaintSource::Coordinator { task } if task == "mail-c")
    ));
    let events = harness.journal().task_events("mail-c-w1").unwrap();
    assert!(!events.iter().any(|e| e.kind == "tool.result"));
    harness.close_task(reopened.task).unwrap();
}

#[test]
fn mail_notified_question_does_not_wake_again_and_remains_answerable() {
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let run = start(&inbox, "mail-c-w1", 1, 5);
    until(|| open(&harness) == 1);
    assert!(harness.admit_mail_turn("mail-c").unwrap());
    let mut engine = ScriptedEngine::new(vec![]);
    harness.run_turn(&mut task, "", &mut engine).unwrap();
    assert!(!harness.admit_mail_turn("mail-c").unwrap());
    assert!(harness.pending_mail("mail-c").unwrap().is_empty());
    respond(&harness, &mut task, "api", "Still answerable");
    finish(&inbox, "mail-c-w1", run).unwrap();
    assert!(answer(&harness, "mail-c-w1", "ask-0").contains("Still answerable"));
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}

#[test]
fn mail_unanswered_question_enforces_current_ceiling_after_expiry_or_cancellation() {
    for cancel in [false, true] {
        let Some((_dir, harness, inbox, mut task)) = setup() else {
            return;
        };
        let run = start(&inbox, "mail-c-w1", 1, if cancel { 10 } else { 1 });
        until(|| open(&harness) == 1);
        harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
        if cancel {
            let question = harness
                .pending_mail("mail-c")
                .unwrap()
                .into_iter()
                .find(|m| m.kind == "question")
                .unwrap();
            harness
                .journal()
                .append("mail-c", None, "mail.cancelled", json!({"id":question.id}))
                .unwrap();
        }
        finish(&inbox, "mail-c-w1", run).unwrap();
        assert_eq!(
            inbox.tasks.lock().unwrap()["mail-c-w1"].mode(),
            PermissionMode::Plan
        );
        assert!(answer(&harness, "mail-c-w1", "ask-0").contains("no answer"));
        let events = harness.journal().task_events("mail-c-w1").unwrap();
        let narrowed = events
            .iter()
            .find(|e| e.kind == "task.mode_changed")
            .unwrap();
        let output = events
            .iter()
            .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "ask-0")
            .unwrap();
        assert!(narrowed.seq < output.seq);
        inbox.close("mail-c-w1");
        harness.close_task(task).unwrap();
    }
}

#[test]
fn mail_question_shown_by_wait_durably_acknowledges_notification_and_stays_answerable() {
    wait_question_recovery(false);
}

#[test]
fn mail_question_shown_by_wait_survives_an_engine_crash_in_standard_restart_recap() {
    wait_question_recovery(true);
}

fn wait_question_recovery(crash: bool) {
    struct WaitForQuestion {
        inbox: Arc<Inbox>,
        run: Option<Running>,
        crash: bool,
    }
    impl Engine for WaitForQuestion {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            let harness = self.inbox.harness.upgrade().unwrap();
            if let Some(ToolResult::Completed { output, .. }) = last {
                assert!(
                    output["stdout"].as_str().unwrap().contains("Which format"),
                    "wait output: {output}"
                );
                assert!(harness.pending_mail("mail-c").unwrap().is_empty());
                assert!(!harness.admit_mail_turn("mail-c").unwrap());
                return if self.crash {
                    Err(EngineError("scripted engine crash".into()))
                } else {
                    Ok(EngineStep::Done)
                };
            }
            // The worker must remain answerable while the coordinator is scheduled,
            // even when the full end-to-end suite is under heavy parallel load.
            self.run = Some(start(&self.inbox, "mail-c-w1", 1, 60));
            until(|| open(&harness) == 1);
            Ok(tool(
                "wait-question",
                "wait",
                json!({"tasks":["api"],"timeout":5}),
            ))
        }
    }
    let Some((_dir, harness, inbox, mut task)) = setup() else {
        return;
    };
    let mut engine = WaitForQuestion {
        inbox: Arc::clone(&inbox),
        run: None,
        crash,
    };
    let result = harness.run_turn(
        &mut task,
        "Wait for a question arriving during this turn",
        &mut engine,
    );
    assert_eq!(result.is_err(), crash);
    let events = harness.journal().task_events("mail-c").unwrap();
    let question = events
        .iter()
        .find(|e| e.kind == "mail.sent" && e.payload["kind"] == "question")
        .unwrap();
    let output = events
        .iter()
        .find(|e| e.kind == "tool.result" && e.payload["toolId"] == "wait-question")
        .unwrap();
    let read = events
        .iter()
        .find(|e| {
            e.kind == "mail.read"
                && e.payload["ids"]
                    .as_array()
                    .unwrap()
                    .contains(&question.payload["id"])
        })
        .unwrap();
    assert!(output.seq < read.seq);
    if crash {
        for recap in [
            termorcharness::harness::recap(&events),
            termorcharness::harness::restart_recap(&events),
        ] {
            assert!(recap.contains("Which format 0?"), "{recap}");
            assert!(recap.contains("wait"), "{recap}");
        }
    }
    assert!(!harness.admit_mail_turn("mail-c").unwrap());
    assert!(harness.pending_mail("mail-c").unwrap().is_empty());
    respond(&harness, &mut task, "api", "Still open after wait");
    assert!(answer(&harness, "mail-c", "answer").contains("Answer accepted"));
    finish(&inbox, "mail-c-w1", engine.run.take().unwrap()).unwrap();
    assert!(answer(&harness, "mail-c-w1", "ask-0").contains("Still open after wait"));
    if crash {
        let worker_events = harness.journal().task_events("mail-c-w1").unwrap();
        assert!(termorcharness::harness::restart_recap(&worker_events)
            .contains("Still open after wait"));
    }
    inbox.close("mail-c-w1");
    harness.close_task(task).unwrap();
}
