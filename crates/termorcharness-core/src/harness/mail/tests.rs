use super::*;
use crate::flags::Flags;
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Decision, StaticApprover};
use std::sync::Arc;

fn harness(path: &std::path::Path, flags: &[&str]) -> Harness {
    let mut config = HarnessConfig::new(path);
    config.flags = Flags::load(
        path,
        None,
        &flags.iter().map(|s| (*s).into()).collect::<Vec<_>>(),
    )
    .unwrap();
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

fn sent(h: &Harness, text: &str) {
    h.accept_mail(Message {
        id: "m-c-1".into(),
        from: "c".into(),
        to: "w".into(),
        kind: "message".into(),
        text: text.into(),
        tainted: false,
        sources: Vec::new(),
        expires_at: None,
        reply_to: None,
        turn: None,
        review: None,
    })
    .unwrap();
}

#[test]
fn accepted_and_interrupted_mail_is_replayed_whole_but_completed_mail_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let text = "Whole message. ".repeat(700);
    let flags = &["orchestration.mail"];
    let h = harness(dir.path(), flags);
    sent(&h, &text);
    drop(h); // Crash between acceptance and inclusion.
    let h = harness(dir.path(), flags);
    assert_eq!(h.pending_mail("w").unwrap()[0].text, text);
    h.record("w", Some(1), "turn.started", json!({"mail": ["m-c-1"]}))
        .unwrap();
    drop(h); // Crash after inclusion, before an end (the recap would truncate it).
    let h = harness(dir.path(), flags);
    h.record("w", Some(1), "turn.interrupted", json!({}))
        .unwrap();
    assert_eq!(h.pending_mail("w").unwrap()[0].text, text);
    h.record("w", Some(2), "turn.started", json!({"mail": ["m-c-1"]}))
        .unwrap();
    h.record("w", Some(2), "turn.finished", json!({})).unwrap();
    // Crash before mail.done: the durable end still prevents a visible duplicate.
    drop(h);
    let h = harness(dir.path(), flags);
    assert!(h.pending_mail("w").unwrap().is_empty());
    assert_eq!(
        h.journal
            .task_events("w")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "mail.sent")
            .count(),
        1
    );
}

#[test]
fn only_accepted_failed_turns_acknowledge_mail_and_sender_copies_are_never_an_inbox() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail"]);
    sent(&h, "hello");
    assert!(h.pending_mail("c").unwrap().is_empty());
    h.record("w", Some(1), "turn.started", json!({"mail":["m-c-1"]}))
        .unwrap();
    h.record(
        "w",
        Some(1),
        "turn.failed",
        json!({"error":"engine failed"}),
    )
    .unwrap();
    assert_eq!(h.pending_mail("w").unwrap().len(), 1);
    h.record("w", Some(2), "turn.started", json!({"mail":["m-c-1"]}))
        .unwrap();
    h.record("w", Some(2), "turn.prompt_accepted", json!({}))
        .unwrap();
    h.record("w", Some(2), "turn.failed", json!({"error":"next failed"}))
        .unwrap();
    drop(h); // No mail.done: accepted + failed must suffice on recovery.
    let h = harness(dir.path(), &["orchestration.mail"]);
    assert!(h.pending_mail("w").unwrap().is_empty());
}

#[test]
fn recipient_masking_keeps_its_provenance_in_both_copies() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail"]);
    h.secrets.lock().unwrap().insert(
        "w".into(),
        Arc::new(crate::secret_values::SecretValues::new(&[(
            ".env".into(),
            vec!["private-mail-secret-123456".into()],
        )])),
    );
    sent(&h, "value private-mail-secret-123456");
    let pending = h.pending_mail("w").unwrap();
    assert!(!pending[0].text.contains("private-mail-secret-123456"));
    assert!(pending[0].tainted);
    assert!(matches!(pending[0].sources[0], TaintSource::Masked { .. }));
    assert_eq!(
        h.journal.task_events("c").unwrap()[0].payload,
        h.journal.task_events("w").unwrap()[0].payload
    );
}

fn finished(h: &Harness, turn: u32) {
    h.record("c", None, "task.created", json!({})).unwrap();
    h.record(
        "w",
        None,
        "task.created",
        json!({"worker":{"coordinator":"c","title":"Worker"}}),
    )
    .unwrap();
    h.record("c", None, "worker.spawned", json!({"task":"w"}))
        .unwrap();
    h.record("w", Some(turn), "turn.finished", json!({}))
        .unwrap();
}

#[test]
fn finished_news_reconciles_after_restart_and_read_news_never_wakes() {
    let dir = tempfile::tempdir().unwrap();
    let flags = &["orchestration.wake"];
    let h = harness(dir.path(), flags);
    finished(&h, 1);
    h.set_wake("c", true).unwrap();
    drop(h);
    let h = harness(dir.path(), flags);
    assert!(h.admit_mail_turn("c").unwrap());
    assert_eq!(h.pending_mail("c").unwrap().len(), 1);
    assert_eq!(h.pending_mail("c").unwrap().len(), 1); // Reconciliation deduplicates.
    let (_, ids) = h.read_finished_mail("c", "w", 1).unwrap();
    h.record("c", None, "mail.read", json!({"ids": ids}))
        .unwrap();
    drop(h);
    let h = harness(dir.path(), flags);
    assert!(!h.admit_mail_turn("c").unwrap());
    assert!(h.pending_mail("c").unwrap().is_empty());
}

#[test]
fn the_eleventh_wake_is_held_across_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let flags = &["orchestration.wake"];
    let h = harness(dir.path(), flags);
    finished(&h, 1);
    assert!(!h.admit_mail_turn("c").unwrap(), "session default is off");
    h.set_wake("c", true).unwrap();
    for _ in 0..10 {
        assert!(h.admit_mail_turn("c").unwrap());
    }
    drop(h);
    let h = harness(dir.path(), flags);
    assert!(!h.admit_mail_turn("c").unwrap());
    let events = h.journal.task_events("c").unwrap();
    assert_eq!(events.iter().filter(|e| e.kind == "mail.wake").count(), 10);
    assert_eq!(
        events.iter().filter(|e| e.kind == "mail.wake_held").count(),
        1
    );
    assert_eq!(
        h.pending_mail("c").unwrap().len(),
        1,
        "human's next turn keeps everything"
    );
}

#[test]
fn flags_off_leave_the_journal_and_tools_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    // `kernel.jobs` lets a session turn its command wakes off: off too here.
    let h = harness(dir.path(), &["kernel.jobs=off"]);
    finished(&h, 1);
    let before = h.journal.last_seq().unwrap();
    h.finished_mail("w").unwrap();
    assert!(h.pending_mail("c").unwrap().is_empty());
    assert!(!h.admit_mail_turn("c").unwrap());
    assert!(h.set_wake("c", true).is_err());
    assert_eq!(h.journal.last_seq().unwrap(), before);
    let caps = crate::engine::Capabilities {
        workers: true,
        ..Default::default()
    };
    assert!(!caps.offers("send_task"));
    assert!(caps.tools().iter().all(|t| t.name != "send_task"));
    let caps = crate::engine::Capabilities { mail: true, ..caps };
    assert!(caps.offers("send_task"));
    assert!(caps.tools().iter().any(|t| t.name == "send_task"));
    assert!(!crate::engine::Capabilities {
        workers: false,
        ..caps
    }
    .offers("send_task"));
}

#[test]
fn the_wake_window_is_sliding_and_excludes_its_boundary() {
    let now = WAKE_WINDOW_MS * 2;
    let event = |ts_ms, kind: &str| Event {
        seq: ts_ms,
        ts_ms,
        task_id: "c".into(),
        turn: None,
        kind: kind.into(),
        payload: json!({}),
    };
    let events = [
        event(now - WAKE_WINDOW_MS - 1, "mail.wake"),
        event(now - WAKE_WINDOW_MS, "mail.wake"),
        event(now - WAKE_WINDOW_MS + 1, "mail.wake"),
        event(now, "mail.wake_held"),
        event(now, "mail.wake"),
    ];
    assert_eq!(wake_count(&events, now), 2);
    assert_eq!(wake_count(&events, now + WAKE_WINDOW_MS), 0);
}

#[test]
fn acknowledging_a_finish_before_its_notification_cannot_create_unread_news() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.wake"]);
    finished(&h, 1);
    let (_, ids) = h.read_finished_mail("c", "w", 1).unwrap();
    h.record("c", None, "mail.read", json!({"ids": ids}))
        .unwrap();
    h.finished_mail("w").unwrap();
    assert!(h.pending_mail("c").unwrap().is_empty());
    assert_eq!(
        h.journal
            .task_events("c")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "mail.sent")
            .count(),
        1
    );
}

#[test]
fn a_missing_sender_copy_is_repaired_without_a_second_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail"]);
    let message = Message {
        id: "m-c-1".into(),
        from: "c".into(),
        to: "w".into(),
        kind: "message".into(),
        text: "Hello".into(),
        tainted: false,
        sources: Vec::new(),
        expires_at: None,
        reply_to: None,
        turn: None,
        review: None,
    };
    h.record("w", None, "mail.sent", json!(message)).unwrap();
    h.accept_mail(message.clone()).unwrap();
    h.accept_mail(message).unwrap();
    assert_eq!(h.journal.task_events("w").unwrap().len(), 1);
    assert_eq!(h.journal.task_events("c").unwrap().len(), 1);
}

#[test]
fn reading_completion_news_preserves_recipient_masking_taint() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.wake"]);
    finished(&h, 1);
    h.secrets.lock().unwrap().insert(
        "c".into(),
        Arc::new(crate::secret_values::SecretValues::new(&[(
            ".env".into(),
            vec!["private-report-secret-123456".into()],
        )])),
    );
    h.record(
        "w",
        Some(1),
        "engine.message",
        json!({"text":"private-report-secret-123456"}),
    )
    .unwrap();
    let (sources, ids) = h.read_finished_mail("c", "w", 1).unwrap();
    assert_eq!(h.pending_mail("c").unwrap().len(), 1);
    h.record("c", None, "mail.read", json!({"ids": ids}))
        .unwrap();
    assert!(sources
        .iter()
        .any(|s| matches!(s, TaintSource::Worker { task } if task == "w")));
    assert!(sources
        .iter()
        .any(|s| matches!(s, TaintSource::Masked { .. })));
    assert!(h.pending_mail("c").unwrap().is_empty());
}

#[test]
fn delivery_restores_in_memory_taint_before_the_engine_receives_the_prompt() {
    if termorcharness_sandbox::testing::backend_or_skip().is_none()
        || termorcharness_kernel::find_python().is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let h = harness(&dir.path().join("data"), &["orchestration.mail"]);
    let folder = dir.path().join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let mut task = h.create_task_in_folder(&folder, "w").unwrap();
    task.coordinator = Some("c".into());
    h.accept_mail(Message {
        id: "m-c-1".into(),
        from: "c".into(),
        to: "w".into(),
        kind: "message".into(),
        text: "New instructions".into(),
        tainted: true,
        expires_at: None,
        reply_to: None,
        turn: None,
        review: None,
        sources: vec![TaintSource::File {
            path: ".env".into(),
        }],
    })
    .unwrap();
    struct Probe<'a>(&'a Harness, String);
    impl crate::engine::Engine for Probe<'_> {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), crate::engine::EngineError> {
            assert!(self
                .0
                .journal
                .task_events("w")
                .unwrap()
                .iter()
                .any(|e| e.kind == "task.tainted" && e.payload["source"]["kind"] == "coordinator"));
            self.1 = prompt.into();
            Ok(())
        }
        fn next(
            &mut self,
            _: Option<crate::engine::ToolResult>,
        ) -> Result<crate::engine::EngineStep, crate::engine::EngineError> {
            Ok(crate::engine::EngineStep::Done)
        }
    }
    task.agents_stop
        .store(true, std::sync::atomic::Ordering::SeqCst);
    task.turn_control.interrupt();
    let mut engine = Probe(&h, String::new());
    h.run_turn(&mut task, "Human request", &mut engine).unwrap();
    assert!(engine.1.contains("New instructions"));
    assert!(!task.agents_stop.load(std::sync::atomic::Ordering::SeqCst));
    assert!(!task.turn_control.interrupted());
    assert!(task
        .taint
        .sources()
        .contains(&TaintSource::Coordinator { task: "c".into() }));
    assert!(task.taint.sources().contains(&TaintSource::File {
        path: ".env".into()
    }));
    assert!(h.pending_mail("w").unwrap().is_empty());
    h.close_task(task).unwrap();
}

fn question(h: &Harness, expires_at: i64) -> Message {
    h.record("c", None, "task.created", json!({})).unwrap();
    h.record(
        "w",
        None,
        "task.created",
        json!({"worker":{"coordinator":"c"}}),
    )
    .unwrap();
    h.record("w", Some(1), "turn.started", json!({})).unwrap();
    let question = Message {
        id: "q-w-1".into(),
        from: "w".into(),
        to: "c".into(),
        kind: "question".into(),
        text: "JSON or YAML?".into(),
        tainted: false,
        sources: Vec::new(),
        expires_at: Some(expires_at),
        reply_to: None,
        turn: Some(1),
        review: None,
    };
    h.accept_mail(question.clone()).unwrap();
    question
}

#[test]
fn questions_remain_open_after_coordinator_turns_but_answers_never_enter_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail"]);
    let q = question(&h, i64::MAX);
    h.record("c", Some(1), "turn.started", json!({"mail":[q.id]}))
        .unwrap();
    h.record("c", Some(1), "turn.finished", json!({})).unwrap();
    assert!(h.pending_mail("c").unwrap().is_empty());
    assert_eq!(h.open_questions_locked("c").unwrap().len(), 1);
    let reply = Message {
        id: "a-c-1".into(),
        from: "c".into(),
        to: "w".into(),
        kind: "answer".into(),
        text: "JSON".into(),
        reply_to: Some(q.id),
        expires_at: None,
        turn: None,
        review: None,
        tainted: false,
        sources: Vec::new(),
    };
    // Crash after acceptance but before the coordinator's copy: reconcile it before
    // an expired deadline or a later turn can cause a second answer.
    h.record("w", None, "mail.sent", json!(reply)).unwrap();
    assert!(h.pending_mail("c").unwrap().is_empty());
    assert!(h.pending_mail("w").unwrap().is_empty());
    assert!(h
        .journal
        .task_events("c")
        .unwrap()
        .iter()
        .any(|e| e.kind == "mail.sent" && e.payload["replyTo"] == "q-w-1"));
}

#[test]
fn question_expiry_and_crashed_worker_cancellation_are_durable_and_idempotent() {
    for cancelled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(dir.path(), &["orchestration.mail"]);
        question(&h, if cancelled { i64::MAX } else { 0 });
        if cancelled {
            h.record("w", Some(1), "turn.interrupted", json!({}))
                .unwrap();
        }
        assert!(h.pending_mail("c").unwrap().is_empty());
        assert!(h.pending_mail("c").unwrap().is_empty());
        for task in ["c", "w"] {
            let events = h.journal.task_events(task).unwrap();
            assert_eq!(
                events
                    .iter()
                    .filter(|e| e.kind
                        == if cancelled {
                            "mail.cancelled"
                        } else {
                            "mail.expired"
                        })
                    .count(),
                1
            );
        }
    }
}

#[test]
fn questions_bypass_the_session_wake_setting_but_keep_the_wake_flag_and_ceiling() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail", "orchestration.wake"]);
    question(&h, i64::MAX);
    assert!(!h.wake_allowed("c").unwrap());
    for _ in 0..10 {
        assert!(h.admit_mail_turn("c").unwrap());
    }
    assert!(!h.admit_mail_turn("c").unwrap());
    drop(h);
    let h = harness(dir.path(), &["orchestration.mail", "orchestration.wake"]);
    assert!(!h.admit_mail_turn("c").unwrap());
    let h = harness(&dir.path().join("wake-off"), &["orchestration.mail"]);
    question(&h, i64::MAX);
    assert!(!h.admit_mail_turn("c").unwrap());
}

#[test]
fn question_capability_is_separate_from_workers_and_requires_mail() {
    use crate::engine::Capabilities;
    let off = Capabilities {
        ask: true,
        ..Default::default()
    };
    assert!(!off.offers("ask_coordinator"));
    assert!(!off.offers("answer"));
    let worker = Capabilities { mail: true, ..off };
    assert!(worker.offers("ask_coordinator"));
    assert!(!worker.offers("spawn_task"));
    assert!(!worker.offers("answer"));
    let coordinator = Capabilities {
        workers: true,
        ..worker
    };
    assert!(coordinator.offers("answer"));
    assert!(!coordinator.offers("ask_coordinator"));
}

#[test]
fn mail_report_masking_and_redaction_provenance_survive_closed_worker_reconciliation() {
    for masked in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let flags = &["orchestration.wake"];
        let h = harness(dir.path(), flags);
        finished(&h, 1);
        let secret = if masked {
            "private-report-value-123456"
        } else {
            "ghp_abcdefghijklmnopqrstuvwxyz1234567890"
        };
        if masked {
            h.secrets.lock().unwrap().insert(
                "w".into(),
                Arc::new(crate::secret_values::SecretValues::new(&[(
                    ".env".into(),
                    vec![secret.into()],
                )])),
            );
        }
        h.record("w", Some(2), "engine.message", json!({"text":secret}))
            .unwrap();
        h.record("w", Some(2), "turn.finished", json!({})).unwrap();
        assert!(!h
            .journal
            .task_events("w")
            .unwrap()
            .iter()
            .any(|e| e.kind == "task.tainted"));
        drop(h); // Lose all in-memory secret values; completion was not yet sent.
        let h = harness(dir.path(), flags);
        let messages = h.pending_mail("c").unwrap();
        let message = messages.iter().find(|m| m.id == "f-w-2").unwrap();
        assert!(message.tainted);
        assert!(!message.text.contains(secret));
        assert!(message.sources.iter().any(|s| if masked {
            matches!(s, TaintSource::Masked { .. })
        } else {
            matches!(s, TaintSource::Redacted { .. })
        }));
        let (sources, _) = h.read_finished_mail("c", "w", 2).unwrap();
        assert!(sources.contains(&TaintSource::Worker { task: "w".into() }));
    }
}

#[test]
fn mail_history_keeps_processed_content_and_provenance_but_not_pending_redelivery() {
    let dir = tempfile::tempdir().unwrap();
    let h = harness(dir.path(), &["orchestration.mail"]);
    sent(&h, "Keep the API compatible");
    h.record(
        "w",
        Some(1),
        "turn.started",
        json!({"consigne":"", "mail":["m-c-1"]}),
    )
    .unwrap();
    h.record("w", Some(1), "turn.finished", json!({})).unwrap();
    let events = h.journal.task_events("w").unwrap();
    for recap in [
        crate::harness::recap(&events),
        h.engine_restart_recap("w").unwrap(),
    ] {
        assert!(recap.contains("Messages from your coordinator"), "{recap}");
        assert!(recap.contains("Keep the API compatible"), "{recap}");
    }
    let request = historical_request(
        &events,
        events.iter().find(|e| e.kind == "turn.started").unwrap(),
    );
    assert!(request.contains("m-c-1 from c"));
    assert!(h.pending_mail("w").unwrap().is_empty());
    h.accept_mail(Message {
        id: "f-x-1".into(),
        from: "x".into(),
        to: "w".into(),
        kind: "finished".into(),
        text: "worker x finished: report".into(),
        tainted: false,
        sources: vec![],
        expires_at: None,
        reply_to: None,
        turn: None,
        review: None,
    })
    .unwrap();
    h.record(
        "w",
        Some(2),
        "turn.started",
        json!({"consigne":"", "mail":["f-x-1"]}),
    )
    .unwrap();
    let events = h.journal.task_events("w").unwrap();
    assert!(!crate::harness::recap(&events).contains("worker x finished"));
    h.record("w", Some(2), "turn.finished", json!({})).unwrap();
    assert!(h
        .engine_restart_recap("w")
        .unwrap()
        .contains("worker x finished: report"));
}

#[test]
fn mail_pre_prompt_failures_keep_included_messages_pending() {
    use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
    use std::sync::atomic::Ordering;
    struct FailingStart;
    impl Engine for FailingStart {
        fn name(&self) -> &str {
            "scripted"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Err(EngineError("start failed".into()))
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            panic!("prompt never accepted")
        }
    }
    if termorcharness_kernel::find_python().is_none() {
        return;
    }
    for kind in ["budget", "place", "start"] {
        let dir = tempfile::tempdir().unwrap();
        let h = harness(&dir.path().join("data"), &["orchestration.mail"]);
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let mut task = h.create_task_in_folder(&folder, "w").unwrap();
        sent(&h, "Never lose this message");
        let mut engine = FailingStart;
        let result = if kind == "budget" {
            h.set_budget(
                &mut task,
                crate::harness::Budget {
                    tokens: Some(1),
                    usd: None,
                },
            )
            .unwrap();
            task.spend.add(&[crate::usage::TokenUsage {
                model: Some("test".into()),
                input: 2,
                ..Default::default()
            }]);
            h.run_turn(&mut task, "", &mut engine)
        } else if kind == "place" {
            h.set_engine_limit("scripted", Some(1)).unwrap();
            h.places.try_take("scripted", "busy").unwrap();
            let stop = task.agents_stop();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    while !h
                        .engine_places()
                        .iter()
                        .any(|p| p.queued.iter().any(|q| q.task == "w"))
                    {
                        assert!(std::time::Instant::now() < deadline);
                        std::thread::yield_now();
                    }
                    stop.store(true, Ordering::SeqCst);
                });
                h.run_turn(&mut task, "", &mut engine)
            })
        } else {
            h.run_turn(&mut task, "", &mut engine)
        };
        let error = result.unwrap_err();
        assert!(
            match kind {
                "budget" => matches!(error, HarnessError::Budget(_)),
                "place" => matches!(error, HarnessError::Queued(_)),
                _ => matches!(error, HarnessError::Engine(_)),
            },
            "{kind}: {error}"
        );
        let events = h.journal.task_events("w").unwrap();
        assert!(
            !events
                .iter()
                .any(|e| matches!(e.kind.as_str(), "mail.done" | "turn.prompt_accepted")),
            "{kind}"
        );
        assert_eq!(h.pending_mail("w").unwrap().len(), 1, "{kind}");
        h.close_task(task).unwrap();
        drop(h);
        let h = harness(&dir.path().join("data"), &["orchestration.mail"]);
        assert_eq!(
            h.pending_mail("w").unwrap()[0].text,
            "Never lose this message",
            "{kind}"
        );
    }
}

#[test]
fn mail_ceiling_is_rechecked_after_waiting_for_an_engine_place() {
    if termorcharness_kernel::find_python().is_none() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let h = harness(&dir.path().join("data"), &["orchestration.mail"]);
    let folder = dir.path().join("folder");
    std::fs::create_dir_all(&folder).unwrap();
    let mut task = h
        .create_task_in_folder_with(&folder, "w", crate::permissions::PermissionMode::Auto, None)
        .unwrap();
    task.coordinator = Some("c".into());
    h.record("c", None, "task.created", json!({"permissionMode":"auto"}))
        .unwrap();
    sent(&h, "Work after admission");
    h.set_engine_limit("scripted", Some(1)).unwrap();
    h.places.try_take("scripted", "busy").unwrap();
    let mut engine = crate::engine::ScriptedEngine::new(vec![]);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !h
                .engine_places()
                .iter()
                .any(|p| p.queued.iter().any(|q| q.task == "w"))
            {
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            }
            h.record(
                "c",
                None,
                "task.mode_changed",
                json!({"from":"auto", "to":"plan"}),
            )
            .unwrap();
            h.places.give_back("busy");
        });
        h.run_turn(&mut task, "", &mut engine).unwrap();
    });
    assert_eq!(task.mode(), crate::permissions::PermissionMode::Plan);
    let events = h.journal.task_events("w").unwrap();
    assert!(
        events
            .iter()
            .find(|e| e.kind == "task.mode_changed")
            .unwrap()
            .seq
            < events
                .iter()
                .find(|e| e.kind == "turn.prompt_accepted")
                .unwrap()
                .seq
    );
    h.close_task(task).unwrap();
}

#[test]
fn mail_deferred_provider_acceptance_keeps_pre_delivery_failures_pending_after_restart() {
    use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
    struct Deferred {
        accept: bool,
        accepted: bool,
        fail_immediately: bool,
    }
    impl Engine for Deferred {
        fn name(&self) -> &str {
            "deferred"
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            self.accepted = false;
            Ok(())
        }
        fn prompt_accepted(&self) -> bool {
            self.accepted
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            if self.accepted || self.fail_immediately || !self.accept {
                self.accepted |= self.accept;
                Err(EngineError(
                    "provider connection/rejection/stream failure".into(),
                ))
            } else {
                self.accepted = true;
                Ok(EngineStep::Say {
                    text: "Provider accepted".into(),
                })
            }
        }
    }
    if termorcharness_kernel::find_python().is_none() {
        return;
    }
    for (accept, fail_immediately) in [(false, true), (true, false), (true, true)] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let h = harness(&data, &["orchestration.mail"]);
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let mut task = h.create_task_in_folder(&folder, "w").unwrap();
        sent(&h, "Only acknowledge provider delivery");
        let mut engine = Deferred {
            accept,
            accepted: false,
            fail_immediately,
        };
        assert!(h.run_turn(&mut task, "Human request", &mut engine).is_err());
        let events = h.journal.task_events("w").unwrap();
        let accepted: Vec<_> = events
            .iter()
            .filter(|e| e.kind == "turn.prompt_accepted")
            .collect();
        assert_eq!(accepted.len(), usize::from(accept));
        if accept && !fail_immediately {
            assert!(
                accepted[0].seq
                    < events
                        .iter()
                        .find(|e| e.kind == "engine.message")
                        .unwrap()
                        .seq
            );
        }
        assert_eq!(h.pending_mail("w").unwrap().is_empty(), accept);
        h.close_task(task).unwrap();
        drop(h);
        let h = harness(&data, &["orchestration.mail"]);
        assert_eq!(h.pending_mail("w").unwrap().is_empty(), accept);
    }
}
