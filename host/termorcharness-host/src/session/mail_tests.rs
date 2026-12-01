//! Exercise the production admission and Postman with journal-backed scripted turns.
use super::*;
use serde_json::json;
use std::time::{Duration, Instant};
use termorcharness_core::flags::Flags;

struct Fixture {
    _dir: tempfile::TempDir,
    harness: Arc<Harness>,
    machine: Arc<crate::reset::gate::Machine>,
    postman: Arc<crate::mail::Postman>,
    shared: Arc<Shared>,
    inbox: Receiver<Command>,
    turns: u32,
}

#[test]
fn update_reservation_defers_and_replays_a_question_wakeup() {
    let mut f = Fixture::new(true);
    f.harness.set_wake("c", false).unwrap();
    f.harness
        .journal()
        .append(
            "w",
            None,
            "task.created",
            json!({"worker":{"coordinator":"c"}}),
        )
        .unwrap();
    f.harness
        .journal()
        .append("w", Some(1), "turn.started", json!({}))
        .unwrap();
    f.harness
        .journal()
        .append(
            "c",
            None,
            "mail.sent",
            json!({
                "id":"q-w-update", "from":"w", "to":"c", "kind":"question", "text":"JSON?",
                "tainted":false, "sources":[], "expiresAt":i64::MAX, "turn":1
            }),
        )
        .unwrap();
    let reservation = f.machine.reserve_update().unwrap();
    f.postman.notify("c");
    assert!(f.inbox.recv_timeout(Duration::from_millis(50)).is_err());
    drop(reservation);
    let (_, ids) = f
        .consume(Duration::from_millis(500))
        .expect("deferred wake was lost");
    assert_eq!(ids, ["q-w-update"]);
}

#[test]
fn update_reservation_replays_plan_advancement() {
    let f = Fixture::with_flags(Some("plan.auto-advance"));
    let reservation = f.machine.reserve_update().unwrap();
    assert!(f.postman.defer_plan("c", false));
    assert!(f.inbox.recv_timeout(Duration::from_millis(50)).is_err());
    drop(reservation);
    assert!(matches!(
        f.inbox.recv_timeout(Duration::from_millis(500)).unwrap(),
        Command::AdvancePlan
    ));
}

impl Fixture {
    fn new(enabled: bool) -> Self {
        Self::with_flags(enabled.then_some("orchestration.mail,orchestration.wake"))
    }

    fn with_flags(flags: Option<&str>) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut config = termorcharness_core::HarnessConfig::new(dir.path().join("data"));
        config.flags = Flags::load(&config.data_dir, flags, &[]).unwrap();
        let machine = crate::reset::gate::machine(&config.data_dir);
        let harness = Arc::new(
            Harness::open(
                config,
                Arc::new(termorcharness_core::permissions::StaticApprover(
                    termorcharness_core::permissions::Decision::Allow,
                )),
                Arc::new(termorcharness_core::NullSink),
            )
            .unwrap(),
        );
        let postman =
            crate::mail::Postman::new(&harness, &machine.sessions, &machine, Arc::default());
        let view = TaskView {
            task_id: "c".into(),
            repo: "/r".into(),
            engine: "codex",
            account: None,
            instance: "codex".into(),
            isolation: engines::Isolation::Kernel,
            state: TaskState::Idle,
            error: None,
        };
        let shared = Arc::new(Shared::new(view, Arc::default(), None));
        {
            let mut admission = shared.admission.lock().unwrap();
            admission.enabled = harness.mail_enabled() || harness.wake_enabled();
            admission.plans_enabled = harness.plan_auto_advance_enabled();
        }
        let (commands, inbox) = mpsc::channel();
        machine.sessions.lock().unwrap().insert(
            "c".into(),
            Session {
                commands,
                shared: Arc::clone(&shared),
                thread: None,
                system_id: None,
                coordinator_id: None,
                coordinator_repo: None,
                queue: Some(queue::Queue {
                    harness: Arc::clone(&harness),
                    dir: dir.path().join("data"),
                }),
            },
        );
        harness
            .journal()
            .append("c", None, "task.created", json!({}))
            .unwrap();
        if harness.wake_enabled() {
            harness.set_wake("c", true).unwrap();
        }
        Self {
            _dir: dir,
            harness,
            machine,
            postman,
            shared,
            inbox,
            turns: 0,
        }
    }

    fn human(&self, text: &str) -> Result<(), String> {
        let mut turn = Turn::mail();
        turn.consigne = text.into();
        self.machine
            .sessions
            .lock()
            .unwrap()
            .get("c")
            .unwrap()
            .send(turn)
    }

    fn wake(&self) {
        self.machine
            .sessions
            .lock()
            .unwrap()
            .get("c")
            .unwrap()
            .deliver()
            .unwrap();
    }

    fn finished(&self, worker: &str) {
        let journal = self.harness.journal();
        journal
            .append(
                worker,
                None,
                "task.created",
                json!({"worker":{"coordinator":"c", "title":worker}}),
            )
            .unwrap();
        journal
            .append("c", None, "worker.spawned", json!({"task":worker}))
            .unwrap();
        journal
            .append(worker, Some(1), "turn.finished", json!({}))
            .unwrap();
        self.postman.notify("c");
    }

    /// Only the engine is scripted: admission, pending reads and wake decisions
    /// below are the same methods used by the real session run loop.
    fn consume(&mut self, timeout: Duration) -> Option<(String, Vec<String>)> {
        let Command::Turn(turn, mail, admission_id) = self.inbox.recv_timeout(timeout).ok()? else {
            panic!("not a turn");
        };
        if !self.shared.take_turn(&self.harness, "c", mail) {
            return None;
        }
        self.turns += 1;
        let ids: Vec<_> = self
            .harness
            .pending_mail("c")
            .unwrap()
            .into_iter()
            .map(|m| m.id)
            .collect();
        self.harness
            .journal()
            .append(
                "c",
                Some(self.turns),
                "turn.started",
                json!({"mail":ids,"consigne":turn.consigne,"admissionId":admission_id}),
            )
            .unwrap();
        self.harness
            .journal()
            .append("c", Some(self.turns), "turn.finished", json!({}))
            .unwrap();
        self.harness
            .journal()
            .append("c", Some(self.turns), "mail.done", json!({"ids":ids}))
            .unwrap();
        self.shared.end_turn(None);
        Some((turn.consigne, ids))
    }
}

#[test]
fn keyed_send_is_admitted_once_even_with_mail_disabled() {
    use crate::attachments::RequestIdentity;
    let mut f = Fixture::new(false);
    let identity = RequestIdentity {
        key_digest: "a".repeat(64),
        request_digest: "b".repeat(64),
    };
    let turn = || {
        let mut turn = Turn::mail();
        turn.consigne = "hello".into();
        turn
    };
    let send = |turn: Turn, identity: &RequestIdentity| {
        f.machine
            .sessions
            .lock()
            .unwrap()
            .get("c")
            .unwrap()
            .send_keyed(turn, identity)
    };
    send(turn(), &identity).unwrap();
    send(turn(), &identity).unwrap();
    let conflicting = RequestIdentity {
        key_digest: identity.key_digest.clone(),
        request_digest: "c".repeat(64),
    };
    assert!(send(turn(), &conflicting)
        .unwrap_err()
        .contains("idempotence"));
    assert_eq!(f.consume(Duration::from_secs(1)).unwrap().0, "hello");
    assert!(f.consume(Duration::from_millis(50)).is_none());
    let queued: Vec<_> = f
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "turn.queued_by_user")
        .collect();
    assert_eq!(queued.len(), 1);
}

#[test]
fn keyed_rpc_send_retries_return_the_original_result_and_reject_conflicts() {
    let f = Fixture::new(false);
    {
        let mut sessions = f.machine.sessions.lock().unwrap();
        let session = sessions.remove("c").unwrap();
        session.shared.view().task_id = "desk-test".into();
        sessions.insert("desk-test".into(), session);
    }
    f.harness
        .journal()
        .append("desk-test", None, "task.created", json!({}))
        .unwrap();
    let host = crate::HarnessHost::open(f._dir.path().join("data"));
    host.ready_ref().unwrap();
    let request = json!({
        "taskId":"desk-test", "consigne":"hello", "attachments":[],
        "model":null, "effort":null, "fast":null, "permissionMode":null,
        "idempotencyKey":"send-1"
    });
    assert_eq!(
        crate::rpc::dispatch(&host, "harness_send", request.clone()).unwrap(),
        json!(null)
    );
    assert_eq!(
        crate::rpc::dispatch(&host, "harness_send", request.clone()).unwrap(),
        json!(null)
    );
    let mut conflict = request.clone();
    conflict["consigne"] = json!("different");
    assert!(crate::rpc::dispatch(&host, "harness_send", conflict)
        .unwrap_err()
        .contains("idempotence"));
    let Command::Turn(turn, false, Some(admission)) =
        f.inbox.recv_timeout(Duration::from_secs(1)).unwrap()
    else {
        panic!("expected one admitted turn")
    };
    assert_eq!(turn.consigne, "hello");
    assert!(f.inbox.recv_timeout(Duration::from_millis(50)).is_err());
    f.harness
        .journal()
        .append(
            "desk-test",
            Some(1),
            "turn.started",
            json!({"admissionId":admission}),
        )
        .unwrap();
    f.machine.sessions.lock().unwrap().remove("desk-test");
    drop(host);
    let reopened = crate::HarnessHost::open(f._dir.path().join("data"));
    assert_eq!(
        crate::rpc::dispatch(&reopened, "harness_send", request).unwrap(),
        json!(null)
    );
    assert!(f.inbox.recv_timeout(Duration::from_millis(50)).is_err());
    assert_eq!(
        f.harness
            .journal()
            .task_events("desk-test")
            .unwrap()
            .iter()
            .filter(|event| event.kind == "turn.queued_by_user")
            .count(),
        1
    );
}

#[test]
fn keyed_rpc_concurrent_requests_preserve_only_the_admitted_attachments() {
    for identical in [false, true] {
        let f = Fixture::new(false);
        let data = f._dir.path().join("data");
        let root = data.join("runtime-context/c");
        termorcharness_platform::private_dir(&root).unwrap();
        let mut winner = Turn::mail();
        winner.consigne = "losing request".into();
        winner.attachments =
            crate::attachments::decode(vec![crate::attachments::AttachmentInput {
                name: if identical { "input.txt" } else { "winner.txt" }.into(),
                content: if identical {
                    "data:text/plain;base64,aGk="
                } else {
                    "data:text/plain;base64,d2lubmVy"
                }
                .into(),
            }])
            .unwrap();
        let winner_attachments = winner.persist_attachments(&root, "winner").unwrap();
        let connection = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        let identity = crate::attachments::RequestIdentity {
            key_digest: "a".repeat(64),
            request_digest: "b".repeat(64),
        };
        let queue = queue::Queue {
            harness: Arc::clone(&f.harness),
            dir: data.clone(),
        };
        let losing_identity = identity.clone();
        let (finished, result) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let mut turn = Turn::mail();
            turn.consigne = "losing request".into();
            turn.attachments =
                crate::attachments::decode(vec![crate::attachments::AttachmentInput {
                    name: "input.txt".into(),
                    content: "data:text/plain;base64,aGk=".into(),
                }])
                .unwrap();
            let admitted = queue.accept_keyed("c", &turn, Some(&losing_identity), None);
            let _ = finished.send(admitted);
        });
        let staged = data.join("runtime-context/c/queued-turns");
        let deadline = Instant::now() + Duration::from_secs(10);
        while !staged
            .read_dir()
            .ok()
            .is_some_and(|entries| entries.count() == 2)
        {
            assert!(
                Instant::now() < deadline,
                "the losing request did not stage its attachment"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // The winner commits while the staged loser waits for the SQLite write lock.
        let payload = json!({"admissionId":"winner", "idempotencyKeyDigest":identity.key_digest,
        "requestDigest":if identical {identity.request_digest} else {"c".repeat(64)},
        "attachments":winner_attachments});
        connection.execute(
        "INSERT INTO events (ts_ms, task_id, turn, kind, payload) VALUES (1, 'c', NULL, 'turn.queued_by_user', ?1)",
        [payload.to_string()],
    ).unwrap();
        connection.execute_batch("COMMIT").unwrap();
        let result = result.recv_timeout(Duration::from_secs(15)).unwrap();
        worker.join().unwrap();
        if identical {
            assert_eq!(result.unwrap(), ("winner".into(), false));
        } else {
            assert!(result.unwrap_err().contains("idempotence"));
        }
        assert_eq!(staged.read_dir().unwrap().count(), 1);
        assert_eq!(
            std::fs::read(staged.join("winner/0")).unwrap(),
            if identical {
                b"hi".as_slice()
            } else {
                b"winner".as_slice()
            }
        );
        let queued: Vec<_> = f
            .harness
            .journal()
            .task_events("c")
            .unwrap()
            .into_iter()
            .filter(|event| event.kind == "turn.queued_by_user")
            .collect();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].payload["admissionId"], "winner");
    }
}

#[test]
fn keyed_rpc_admission_storage_failure_preserves_staged_attachments() {
    let f = Fixture::new(false);
    let data = f._dir.path().join("data");
    let connection = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
    connection.execute_batch("BEGIN IMMEDIATE").unwrap();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: data.clone(),
    };
    let (finished, result) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut turn = Turn::mail();
        turn.consigne = "not confirmed".into();
        turn.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
            name: "input.txt".into(),
            content: "data:text/plain;base64,aGk=".into(),
        }])
        .unwrap();
        let identity = crate::attachments::RequestIdentity {
            key_digest: "d".repeat(64),
            request_digest: "e".repeat(64),
        };
        let admitted = queue.accept_keyed("c", &turn, Some(&identity), None);
        let _ = finished.send(admitted);
    });
    let error = result
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
        .unwrap_err();
    worker.join().unwrap();
    assert!(!error.contains("idempotence"), "{error}");
    connection.execute_batch("ROLLBACK").unwrap();
    let staged = data.join("runtime-context/c/queued-turns");
    let entries: Vec<_> = staged
        .read_dir()
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(entries.len(), 1);
    assert_eq!(std::fs::read(entries[0].join("0")).unwrap(), b"hi");
    assert!(f
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .iter()
        .all(|event| event.kind != "turn.queued_by_user"));
}

#[test]
fn keyed_rpc_resume_returns_the_saved_response_after_a_lost_ack_and_restart() {
    let f = Fixture::new(false);
    {
        let mut sessions = f.machine.sessions.lock().unwrap();
        let session = sessions.remove("c").unwrap();
        session.shared.view().task_id = "desk-test".into();
        sessions.insert("desk-test".into(), session);
    }
    f.harness
        .journal()
        .append("desk-test", None, "task.created", json!({}))
        .unwrap();
    let host = crate::HarnessHost::open(f._dir.path().join("data"));
    host.ready_ref().unwrap();
    let request = json!({
        "taskId":"desk-test", "engine":"codex", "workers":false,
        "consigne":"hello", "attachments":[], "model":null, "effort":null,
        "fast":null, "permissionMode":null, "idempotencyKey":"resume-1"
    });
    let identity = crate::rpc::request_identity("harness_resume", &request)
        .unwrap()
        .unwrap();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut turn = Turn::mail();
    turn.consigne = "hello".into();
    let response = json!({"taskId":"desk-test", "state":"starting"});
    let (id, created) = queue
        .accept_keyed("desk-test", &turn, Some(&identity), Some(&response))
        .unwrap();
    assert!(created);
    assert_eq!(
        crate::rpc::dispatch(&host, "harness_resume", request.clone()).unwrap(),
        response
    );
    f.harness
        .journal()
        .append(
            "desk-test",
            Some(1),
            "turn.started",
            json!({"admissionId":id}),
        )
        .unwrap();
    f.machine.sessions.lock().unwrap().remove("desk-test");
    assert_eq!(
        crate::rpc::dispatch(&host, "harness_resume", request.clone()).unwrap(),
        response
    );
    let mut conflict = request;
    conflict["consigne"] = json!("different");
    assert!(crate::rpc::dispatch(&host, "harness_resume", conflict)
        .unwrap_err()
        .contains("idempotence"));
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.machine.stop();
        self.machine
            .join(Instant::now() + Duration::from_secs(5))
            .unwrap();
    }
}

#[test]
fn mail_two_workers_finishing_close_together_give_one_debounced_turn() {
    let mut f = Fixture::new(true);
    f.finished("w1");
    f.finished("w2");
    assert!(matches!(
        f.inbox.recv_timeout(Duration::from_millis(100)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    let (prompt, ids) = f.consume(Duration::from_secs(5)).unwrap();
    assert!(prompt.is_empty());
    assert_eq!(ids, ["f-w1-1", "f-w2-1"]);
    assert!(f.consume(Duration::from_millis(100)).is_none());
    assert_eq!(f.turns, 1);
    assert_eq!(
        f.harness
            .journal()
            .task_events("c")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "mail.wake")
            .count(),
        1
    );
}

#[test]
fn mail_wake_and_human_send_are_accepted_in_both_orders_without_an_empty_turn() {
    let timeout = Duration::from_secs(1);
    // Wake wins admission, human follows while it is queued.
    let mut f = Fixture::new(true);
    f.finished("w1");
    f.wake();
    f.human("Human after wake").unwrap();
    assert_eq!(f.consume(timeout).unwrap().1, ["f-w1-1"]);
    assert_eq!(f.consume(timeout).unwrap().0, "Human after wake");
    assert_eq!(f.turns, 2, "one mail turn and the human's turn");
    assert!(f.consume(Duration::from_millis(50)).is_none());
    // Human wins: delivery in that turn consumes everything; a late wake is a no-op.
    let mut f = Fixture::new(true);
    f.finished("w2");
    f.human("Human before wake").unwrap();
    f.wake(); // While the human is queued, no automatic turn is admitted.
    let (prompt, ids) = f.consume(timeout).unwrap();
    assert_eq!(prompt, "Human before wake");
    assert_eq!(ids, ["f-w2-1"]);
    f.wake(); // Queued before checking mail: consumption must drop this stale wake.
    assert!(f.consume(timeout).is_none());
    assert_eq!(f.turns, 1);
}

#[test]
fn finished_commands_wake_an_idle_session_without_the_mail_queue() {
    // Mail and wake flags off; `kernel.jobs` on by default, as the session sets it up.
    let mut f = Fixture::new(false);
    if !f.harness.jobs_enabled() {
        return; // A backend without background commands.
    }
    f.shared.admission.lock().unwrap().job_wakes = true;
    let finished = |f: &Fixture, id: &str| {
        f.harness
            .journal()
            .append(
                "c",
                Some(1),
                "kernel.job_finished",
                json!({"id": id, "status": "succeeded", "exitCode": 0, "durationMs": 9}),
            )
            .unwrap();
        f.postman.notify("c");
    };
    finished(&f, "1-1");
    // Grouped for two seconds, then one automatic turn.
    assert!(f.consume(Duration::from_secs(4)).is_some());
    assert_eq!(f.turns, 1);
    let events = f.harness.journal().task_events("c").unwrap();
    assert!(events
        .iter()
        .any(|e| e.kind == "mail.wake" && e.payload["rlmJobs"] == json!(["1-1"])));
    // Human turns keep the old busy refusal: no durable queue came with the wakes.
    f.shared.end_turn(None);
    f.human("First").unwrap();
    assert_eq!(f.human("Second").unwrap_err(), "la tâche travaille déjà");
    // Turned off by the session: a finished command no longer starts a turn.
    let _ = f.consume(Duration::from_millis(200));
    f.shared.end_turn(None);
    f.harness.set_wake("c", false).unwrap();
    finished(&f, "2-1");
    assert!(f.consume(Duration::from_secs(3)).is_none());
}

#[test]
fn mail_human_turns_queue_while_running_and_close_seals_admission() {
    let f = Fixture::new(true);
    f.human("First").unwrap();
    f.human("Second").unwrap();
    f.shared.end_turn(None);
    assert_eq!(
        f.shared.view().state,
        TaskState::Running,
        "queued work cannot appear idle"
    );
    let sessions = f.machine.sessions.lock().unwrap();
    sessions.get("c").unwrap().close();
    assert!(sessions.get("c").unwrap().send(Turn::mail()).is_err());
}

#[test]
fn mail_flags_off_preserve_the_old_busy_refusal() {
    let f = Fixture::new(false);
    f.human("First").unwrap();
    assert_eq!(f.human("Second").unwrap_err(), "la tâche travaille déjà");
}

#[test]
fn mail_a_failed_preparation_does_not_retry_the_same_inbox_forever() {
    let f = Fixture::new(true);
    // Give this session the journal of a worker, whose mail turns have no debounce.
    f.harness.journal().delete_task("c").unwrap();
    f.harness
        .journal()
        .append(
            "c",
            None,
            "task.created",
            json!({"worker":{"coordinator":"parent"}}),
        )
        .unwrap();
    // A direct recipient message keeps the test independent of the engine and kernel.
    f.harness.journal().append("c", None, "mail.sent", json!({"id":"m-parent-1","from":"parent","to":"c", "kind":"message","text":"Work", "tainted":false,"sources":[]})).unwrap();
    assert_eq!(f.harness.pending_mail("c").unwrap().len(), 1);
    f.postman.turn_ended("c", None, true);
    assert!(matches!(
        f.inbox.recv_timeout(Duration::from_millis(50)),
        Err(mpsc::RecvTimeoutError::Timeout)
    ));
    assert_eq!(f.harness.pending_mail("c").unwrap().len(), 1);
    f.human("Retry now").unwrap();
}

#[test]
fn mail_question_wakes_immediately_without_session_opt_in_and_uses_normal_admission() {
    let mut f = Fixture::new(true);
    f.harness.set_wake("c", false).unwrap();
    let journal = f.harness.journal();
    journal
        .append(
            "w",
            None,
            "task.created",
            json!({"worker":{"coordinator":"c"}}),
        )
        .unwrap();
    journal
        .append("w", Some(1), "turn.started", json!({}))
        .unwrap();
    journal
        .append(
            "c",
            None,
            "mail.sent",
            json!({
                "id":"q-w-1", "from":"w", "to":"c", "kind":"question", "text":"JSON?",
                "tainted":false, "sources":[], "expiresAt":i64::MAX, "turn":1
            }),
        )
        .unwrap();
    f.postman.notify("c");
    let (text, ids) = f
        .consume(Duration::from_millis(500))
        .expect("question was debounced or held");
    assert!(text.is_empty());
    assert_eq!(ids, ["q-w-1"]);
    assert!(f
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .iter()
        .any(|e| e.kind == "mail.wake"));
    f.postman.turn_ended("c", None, false);
    f.postman.notify("c");
    assert!(
        f.consume(Duration::from_millis(100)).is_none(),
        "same question woke again"
    );
}

#[test]
fn mail_queued_human_request_survives_a_crash_with_attachments_and_stable_admission() {
    let f = Fixture::new(true);
    f.finished("w");
    f.wake();
    let mut turn = Turn::mail();
    turn.consigne = "Human accepted behind wake".into();
    turn.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "input.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    turn.permission_mode = Some(PermissionMode::Plan);
    turn.model = Some(termorcharness_core::engine::ModelChoice {
        model: Some("model".into()),
        effort: Some("high".into()),
        fast: None,
    });
    f.machine
        .sessions
        .lock()
        .unwrap()
        .get("c")
        .unwrap()
        .send(turn)
        .unwrap();
    let events = f.harness.journal().task_events("c").unwrap();
    let accepted = events
        .iter()
        .find(|e| e.kind == "turn.queued_by_user")
        .expect("send succeeded without durable acceptance");
    let id = accepted.payload["admissionId"].as_str().unwrap().to_owned();
    assert!(accepted.payload["attachments"][0]["path"].is_string());
    // Lose the in-memory session and its commands; reopen the same durable journal.
    f.machine.sessions.lock().unwrap().remove("c");
    let mut config = termorcharness_core::HarnessConfig::new(f._dir.path().join("data"));
    config.flags = Flags::load(
        &config.data_dir,
        Some("orchestration.mail,orchestration.wake"),
        &[],
    )
    .unwrap();
    let reopened = Arc::new(
        Harness::open(
            config,
            Arc::new(termorcharness_core::permissions::StaticApprover(
                termorcharness_core::permissions::Decision::Allow,
            )),
            Arc::new(termorcharness_core::NullSink),
        )
        .unwrap(),
    );
    let queue = queue::Queue {
        harness: reopened,
        dir: f._dir.path().join("data"),
    };
    let mut recovered = queue.recover("c").unwrap();
    assert_eq!(recovered.len(), 1);
    let (turn, recovered_id) = recovered.remove(0);
    assert_eq!(recovered_id, id);
    assert_eq!(turn.consigne, "Human accepted behind wake");
    assert_eq!(turn.permission_mode, Some(PermissionMode::Plan));
    assert_eq!(turn.model.unwrap().effort.as_deref(), Some("high"));
    let folder = f._dir.path().join("attachments-proof");
    std::fs::create_dir_all(&folder).unwrap();
    let mut restored = Turn::mail();
    restored.attachments = turn.attachments;
    let prompt = restored.into_prompt(&folder).unwrap();
    let path = prompt.lines().find_map(|l| l.strip_prefix("- ")).unwrap();
    assert_eq!(std::fs::read(folder.join(path)).unwrap(), b"hi");
    queue
        .harness
        .journal()
        .append("c", Some(1), "turn.started", json!({"admissionId":id}))
        .unwrap();
    assert!(
        queue.recover("c").unwrap().is_empty(),
        "already run request duplicated"
    );
}

#[test]
fn mail_resume_is_admitted_before_recovered_turns_and_survives_a_second_crash_once() {
    let f = Fixture::new(true);
    let data = f._dir.path().join("data");
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: data.clone(),
    };
    let mut older = Turn::mail();
    older.consigne = "Previously queued human request".into();
    let older_id = queue.accept("c", &older).unwrap();
    let mut resume = Turn::mail();
    resume.consigne = "New resume instruction".into();
    resume.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "resume.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    // This is the reopen path Session::spawn runs before starting its session thread.
    let initial = queue.reopen("c", resume).unwrap();
    assert_eq!(initial.len(), 2);
    assert_eq!(initial[0].1, older_id);
    let resume_id = initial[1].1.clone();
    assert_ne!(resume_id, older_id);
    let accepted = f.harness.journal().task_events("c").unwrap();
    assert_eq!(
        accepted
            .iter()
            .filter(|e| e.kind == "turn.queued_by_user")
            .count(),
        2
    );
    let saved = accepted
        .iter()
        .find(|e| e.payload["admissionId"] == resume_id)
        .unwrap();
    assert_eq!(saved.payload["consigne"], "New resume instruction");
    assert!(saved.payload["attachments"][0]["path"].is_string());
    // Crash while the older request runs: all in-memory queued commands are lost.
    f.harness
        .journal()
        .append(
            "c",
            Some(1),
            "turn.started",
            json!({"admissionId":older_id}),
        )
        .unwrap();
    drop(initial);
    drop(queue);
    drop(f.machine.sessions.lock().unwrap().remove("c"));
    let mut config = termorcharness_core::HarnessConfig::new(&data);
    config.flags = Flags::load(&data, Some("orchestration.mail,orchestration.wake"), &[]).unwrap();
    let reopened = Arc::new(
        Harness::open(
            config,
            Arc::new(termorcharness_core::permissions::StaticApprover(
                termorcharness_core::permissions::Decision::Allow,
            )),
            Arc::new(termorcharness_core::NullSink),
        )
        .unwrap(),
    );
    let queue = queue::Queue {
        harness: reopened,
        dir: data,
    };
    let mut recovered = queue.recover("c").unwrap();
    assert_eq!(recovered.len(), 1);
    let (resume, id) = recovered.remove(0);
    assert_eq!(id, resume_id);
    assert_eq!(resume.consigne, "New resume instruction");
    let folder = f._dir.path().join("restored-resume");
    std::fs::create_dir(&folder).unwrap();
    let prompt = resume.into_prompt(&folder).unwrap();
    let path = prompt
        .lines()
        .find_map(|line| line.strip_prefix("- "))
        .unwrap();
    assert_eq!(std::fs::read(folder.join(path)).unwrap(), b"hi");
    queue
        .harness
        .journal()
        .append("c", Some(2), "turn.started", json!({"admissionId":id}))
        .unwrap();
    assert!(
        queue.recover("c").unwrap().is_empty(),
        "resume duplicated after consumption"
    );
}

#[test]
fn mail_failed_full_admission_is_terminal_and_reopen_preserves_later_plan() {
    let f = Fixture::new(true);
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut a = Turn::mail();
    a.consigne = "A: fails model preparation".into();
    a.permission_mode = Some(PermissionMode::Full);
    a.model = Some(termorcharness_core::engine::ModelChoice {
        model: Some("invalid".into()),
        ..Default::default()
    });
    let a_id = queue.accept("c", &a).unwrap();
    // The run loop changes mode before model preparation can fail.
    let journal = f.harness.journal();
    journal
        .append("c", None, "task.mode_changed", json!({"to":"full"}))
        .unwrap();
    f.harness
        .fail_queued_turn("c", &a_id, "unknown model: invalid")
        .unwrap();
    f.harness
        .fail_queued_turn("c", &a_id, "duplicate retry")
        .unwrap();
    let mut b = Turn::mail();
    b.consigne = "B: completes in Plan".into();
    b.permission_mode = Some(PermissionMode::Plan);
    let b_id = queue.accept("c", &b).unwrap();
    journal
        .append("c", None, "task.mode_changed", json!({"to":"plan"}))
        .unwrap();
    journal
        .append("c", Some(1), "turn.started", json!({"admissionId":b_id}))
        .unwrap();
    journal
        .append("c", Some(1), "turn.finished", json!({}))
        .unwrap();
    // Reopening uses the current journaled mode; absent resume mode is not Ask/Full.
    let mut resume = Turn::mail();
    resume.consigne = "Resume without changing mode".into();
    let mut config = termorcharness_core::HarnessConfig::new(f._dir.path().join("data"));
    config.flags = Flags::load(
        &config.data_dir,
        Some("orchestration.mail,orchestration.wake"),
        &[],
    )
    .unwrap();
    let reopened = Arc::new(
        Harness::open(
            config,
            Arc::new(termorcharness_core::permissions::StaticApprover(
                termorcharness_core::permissions::Decision::Allow,
            )),
            Arc::new(termorcharness_core::NullSink),
        )
        .unwrap(),
    );
    let queue = queue::Queue {
        harness: reopened,
        dir: f._dir.path().join("data"),
    };
    let recovered = queue.reopen("c", resume).unwrap();
    assert_eq!(recovered.len(), 1, "failed A must never run again");
    assert_eq!(recovered[0].0.permission_mode, None);
    assert_eq!(recovered[0].0.consigne, "Resume without changing mode");
    let events = journal.task_events("c").unwrap();
    let failures: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "turn.admission_failed")
        .collect();
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0].payload["admissionId"], a_id);
    assert_eq!(failures[0].payload["reason"], "unknown model: invalid");
    assert_eq!(
        events
            .iter()
            .rev()
            .find(|e| e.kind == "task.mode_changed")
            .unwrap()
            .payload["to"],
        "plan"
    );
}

#[test]
fn mail_recovered_options_never_override_a_later_choice_including_resume() {
    for later_completed in [false, true] {
        let f = Fixture::new(true);
        let queue = queue::Queue {
            harness: Arc::clone(&f.harness),
            dir: f._dir.path().join("data"),
        };
        f.harness
            .journal()
            .append("c", None, "task.mode_changed", json!({"to":"full"}))
            .unwrap();
        let mut a = Turn::mail();
        a.consigne = "Older pending text".into();
        a.permission_mode = Some(PermissionMode::Full);
        a.model = Some(termorcharness_core::engine::ModelChoice {
            model: Some("old".into()),
            ..Default::default()
        });
        queue.accept("c", &a).unwrap();
        let mut b = Turn::mail();
        b.consigne = "Newer choice".into();
        b.permission_mode = Some(PermissionMode::Plan);
        b.model = Some(termorcharness_core::engine::ModelChoice {
            model: Some("new".into()),
            ..Default::default()
        });
        if later_completed {
            let b_id = queue.accept("c", &b).unwrap();
            f.harness
                .journal()
                .append("c", None, "task.mode_changed", json!({"to":"plan"}))
                .unwrap();
            f.harness
                .journal()
                .append("c", Some(1), "turn.started", json!({"admissionId":b_id}))
                .unwrap();
            f.harness
                .journal()
                .append("c", Some(1), "turn.finished", json!({}))
                .unwrap();
            b = Turn::mail();
        }
        let recovered = queue.reopen("c", b).unwrap();
        assert_eq!(recovered.len(), 2);
        assert_eq!(recovered[0].0.consigne, "Older pending text");
        assert_eq!(recovered[0].0.permission_mode, Some(PermissionMode::Plan));
        assert!(recovered[0].0.model.is_none());
        if !later_completed {
            assert_eq!(recovered[1].0.permission_mode, Some(PermissionMode::Plan));
            assert_eq!(
                recovered[1].0.model.as_ref().unwrap().model.as_deref(),
                Some("new")
            );
        }
    }
}

#[test]
fn mail_recovery_rejects_corrupted_staged_attachment_without_running_it() {
    let f = Fixture::new(true);
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut turn = Turn::mail();
    turn.consigne = "Read the attachment".into();
    turn.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "input.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    let id = queue.accept("c", &turn).unwrap();
    std::fs::write(
        queue
            .dir
            .join("runtime-context/c/queued-turns")
            .join(&id)
            .join("0"),
        b"no",
    )
    .unwrap();
    assert!(queue.recover("c").unwrap().is_empty());
    let events = queue.harness.journal().task_events("c").unwrap();
    assert!(events.iter().any(|event| {
        event.kind == "turn.admission_failed"
            && event.payload["admissionId"] == id
            && event.payload.to_string().contains("altérée")
    }));
    assert!(!events.iter().any(|event| event.kind == "turn.started"));
    assert!(queue.recover("c").unwrap().is_empty());
}

#[test]
fn mail_recovery_does_not_borrow_a_later_grant_or_block_on_a_missing_attachment() {
    let f = Fixture::new(true);
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut broken = Turn::mail();
    broken.consigne = "Missing attachment".into();
    broken.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "input.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    let broken_id = queue.accept("c", &broken).unwrap();
    std::fs::remove_file(
        queue
            .dir
            .join("runtime-context/c/queued-turns")
            .join(&broken_id)
            .join("0"),
    )
    .unwrap();
    let mut plan = Turn::mail();
    plan.consigne = "Inspect only".into();
    plan.permission_mode = Some(PermissionMode::Plan);
    let plan_id = queue.accept("c", &plan).unwrap();
    let mut resume = Turn::mail();
    resume.consigne = "New instruction".into();
    resume.permission_mode = Some(PermissionMode::Full);
    let recovered = queue.reopen("c", resume).unwrap();
    assert_eq!(recovered.len(), 2);
    assert_eq!(recovered[0].1, plan_id);
    assert_eq!(recovered[0].0.permission_mode, Some(PermissionMode::Plan));
    assert_eq!(recovered[1].0.permission_mode, Some(PermissionMode::Full));
    assert!(queue
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .iter()
        .any(|event| {
            event.kind == "turn.admission_failed" && event.payload["admissionId"] == broken_id
        }));
    assert_eq!(queue.recover("c").unwrap().len(), 2);
}

#[test]
fn completion_enqueues_plan_admission_without_a_coordinator_turn() {
    let disabled = Fixture::new(false);
    disabled.postman.turn_ended("worker", Some("c"), false);
    assert!(matches!(
        disabled.inbox.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));

    let enabled = Fixture::with_flags(Some("plan.auto-advance"));
    enabled.postman.turn_ended("worker", Some("c"), false);
    enabled
        .postman
        .turn_ended("another-worker", Some("c"), false);
    assert!(matches!(enabled.inbox.try_recv(), Ok(Command::AdvancePlan)));
    assert!(matches!(
        enabled.inbox.try_recv(),
        Err(mpsc::TryRecvError::Empty)
    ));
    assert_eq!(enabled.shared.view().state, TaskState::Idle);
    assert_eq!(enabled.shared.admission.lock().unwrap().queued, 0);
    assert_eq!(enabled.harness.journal().task_events("c").unwrap().len(), 1);
}
