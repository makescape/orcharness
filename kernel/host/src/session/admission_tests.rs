//! Exercise the production admission and Postman with journal-backed scripted turns:
//! keyed human requests, their durable recovery and the wakes of finished commands.
use super::*;
use crate::attachments::RequestIdentity;
use orcharness_kernel_core::flags::Flags;
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

struct Fixture {
    _dir: tempfile::TempDir,
    harness: Arc<Harness>,
    machine: Arc<crate::reset::gate::Machine>,
    postman: Arc<crate::mail::Postman>,
    shared: Arc<Shared>,
    inbox: Receiver<Command>,
    turns: u32,
}

/// A keyed request of its own, as a client's retry-safe send brings it.
fn identity() -> RequestIdentity {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    RequestIdentity {
        key_digest: format!("{n:064x}"),
        request_digest: "f".repeat(64),
        expected_turn: None,
        decision: None,
    }
}

/// Durably admitted under a fresh key; its admission id.
fn accept(queue: &queue::Queue, task: &str, turn: &Turn) -> String {
    queue.accept_keyed(task, turn, &identity(), None).unwrap().0
}

/// The admission of a resumed task: its new request first, then what was pending.
fn reopen(queue: &queue::Queue, task: &str, turn: Turn) -> Vec<(Turn, String)> {
    queue
        .reopen_keyed(task, turn, &identity(), &json!({}))
        .unwrap()
}

fn reopened_harness(data: &std::path::Path) -> Arc<Harness> {
    let mut config = orcharness_kernel_core::HarnessConfig::new(data);
    config.flags = Flags::load(data, None, &[]).unwrap();
    Arc::new(
        Harness::open(
            config,
            Arc::new(orcharness_kernel_core::permissions::StaticApprover(
                orcharness_kernel_core::permissions::Decision::Allow,
            )),
            Arc::new(orcharness_kernel_core::NullSink),
        )
        .unwrap(),
    )
}

fn job_finished(f: &Fixture, id: &str) {
    f.harness
        .journal()
        .append(
            "c",
            Some(1),
            "kernel.job_finished",
            json!({"id": id, "status": "succeeded", "exitCode": 0, "durationMs": 9}),
        )
        .unwrap();
}

#[test]
fn update_reservation_defers_and_replays_a_job_wake() {
    let mut f = Fixture::new();
    if !f.harness.jobs_enabled() {
        return; // A backend without background commands.
    }
    f.shared.admission.lock().unwrap().job_wakes = true;
    job_finished(&f, "1-1");
    let reservation = f.machine.reserve_update().unwrap();
    f.postman.notify("c");
    assert!(f.inbox.recv_timeout(Duration::from_millis(50)).is_err());
    drop(reservation);
    assert!(
        f.consume(Duration::from_secs(4)).is_some(),
        "deferred wake was lost"
    );
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let harness = reopened_harness(&dir.path().join("data"));
        let machine = crate::reset::gate::machine(&dir.path().join("data"));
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

    /// Only the engine is scripted: admission and wake decisions below are the same
    /// methods used by the real session run loop. The consigne of the turn taken.
    fn consume(&mut self, timeout: Duration) -> Option<String> {
        let Command::Turn(turn, source, admission_id) = self.inbox.recv_timeout(timeout).ok()?
        else {
            panic!("not a turn");
        };
        if !self
            .shared
            .take_turn(&self.harness, "c", source == TurnSource::Mail)
        {
            return None;
        }
        self.turns += 1;
        self.harness
            .journal()
            .append(
                "c",
                Some(self.turns),
                "turn.started",
                json!({"consigne":turn.consigne,"admissionId":admission_id}),
            )
            .unwrap();
        self.harness
            .journal()
            .append("c", Some(self.turns), "turn.finished", json!({}))
            .unwrap();
        self.shared.end_turn(None);
        Some(turn.consigne)
    }
}

#[test]
fn keyed_send_is_admitted_once() {
    let mut f = Fixture::new();
    let identity = RequestIdentity {
        key_digest: "a".repeat(64),
        request_digest: "b".repeat(64),
        expected_turn: None,
        decision: None,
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
        expected_turn: None,
        decision: None,
    };
    assert!(send(turn(), &conflicting)
        .unwrap_err()
        .contains("idempotency"));
    assert_eq!(f.consume(Duration::from_secs(1)).unwrap(), "hello");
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

/// A message bound to a turn (`expectedTurn`) that is not the last one is not journaled; an
/// admitted one that waits says so, and holds back another bound to the same turn.
#[test]
fn a_send_bound_to_a_turn_is_admitted_only_after_it() {
    let f = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let bound = |expected| RequestIdentity {
        expected_turn: Some(expected),
        ..identity()
    };
    let mut turn = Turn::mail();
    turn.consigne = "hello".into();
    let admit = |identity: &RequestIdentity| queue.accept_keyed("c", &turn, identity, None);
    let changed = orcharness_rpc::admission::EXPECTED_TURN_CHANGED;
    assert_eq!(admit(&bound(1)).unwrap_err(), changed);
    let first = bound(0);
    let (id, created) = admit(&first).unwrap();
    assert!(created);
    // Nothing ran yet, and still the thread is not where the client saw it.
    assert_eq!(admit(&bound(0)).unwrap_err(), changed);
    assert_eq!(admit(&first).unwrap(), (id.clone(), false));
    let journal = f.harness.journal();
    journal
        .append("c", Some(1), "turn.started", json!({ "admissionId": id }))
        .unwrap();
    assert_eq!(admit(&bound(0)).unwrap_err(), changed);
    // An event that is no turn changes nothing to the turn the client saw.
    journal
        .append("c", None, "task.title_set", json!({ "title": "t" }))
        .unwrap();
    assert!(admit(&bound(1)).unwrap().1);
    let events = journal.task_events("c").unwrap();
    let queued = events.iter().filter(|e| e.kind == "turn.queued_by_user");
    assert_eq!(queued.count(), 2);
}

/// While a turn runs, a keyed send under a new key is refused like an unkeyed one, and
/// nothing is journaled for it; the repeat of the admitted key still succeeds.
#[test]
fn a_new_keyed_send_during_a_turn_is_refused_without_admission() {
    let f = Fixture::new();
    let send = |text: &str, identity: &RequestIdentity| {
        let mut turn = Turn::mail();
        turn.consigne = text.into();
        f.machine
            .sessions
            .lock()
            .unwrap()
            .get("c")
            .unwrap()
            .send_keyed(turn, identity)
    };
    let first = identity();
    send("first", &first).unwrap();
    assert_eq!(
        send("second", &identity()).unwrap_err(),
        "the task is already working"
    );
    send("first", &first).unwrap();
    let queued = f
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "turn.queued_by_user")
        .count();
    assert_eq!(queued, 1);
}

#[test]
fn fresh_context_recovery_preserves_the_original_choice_and_consumed_receipt() {
    let f = Fixture::new();
    let id = "desk-fresh-1";
    let dir = f._dir.path().join("data");
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: dir.clone(),
    };
    let journal = f.harness.journal();
    let created = journal.append(id, None, "task.created",
        json!({"instance":"claude","account":"default","permissionMode":"auto","repo":dir,"worktree":dir})).unwrap();
    journal
        .append(
            id,
            None,
            "engine.claude.isolation",
            json!({"isolation":"kernel"}),
        )
        .unwrap();
    journal
        .append(id, Some(1), "turn.started", json!({"consigne":"OLD"}))
        .unwrap();
    journal
        .append(id, Some(1), "turn.finished", json!({}))
        .unwrap();
    let method = orcharness_rpc::methods::SEND_FRESH;
    let mut params = json!({
        "taskId":id, "consigne":"NEW", "attended":true, "attachments":[], "engine":"claude",
        "model":"haiku", "effort":"medium", "idempotencyKey":"same-request", "expectedTurn":1,
        "expectedCreated":created.seq, "expectedCreatedMs":created.ts_ms
    });
    let identity = crate::rpc::request_identity(method, &params)
        .unwrap()
        .unwrap();
    let mut turn = Turn::mail();
    turn.consigne = "NEW".into();
    turn.model =
        crate::api::model_choice(Some("haiku".into()), Some("medium".into()), None).unwrap();
    turn.attended = true;
    let admit = || {
        queue
            .accept(
                id,
                &turn,
                &identity,
                None,
                Some(orcharness_kernel_core::harness::FreshContext {
                    turn: 1,
                    created: (created.seq, created.ts_ms),
                    account: "default",
                    instance: "claude",
                }),
            )
            .unwrap()
    };
    let (fresh, new) = admit();
    assert!(new);
    assert_eq!(admit(), (fresh.clone(), false));
    let recovered = queue::Queue {
        harness: reopened_harness(&dir),
        dir: dir.clone(),
    };
    let mut later = Turn::mail();
    later.consigne = "LATER".into();
    later.attended = true;
    later.model =
        crate::api::model_choice(Some("sonnet".into()), Some("high".into()), None).unwrap();
    let turns = reopen(&recovered, id, later);
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0].1, fresh);
    assert_eq!(turns[0].0.consigne, "NEW");
    assert_eq!(turns[0].0.model, turn.model);
    assert_eq!(turns[1].0.consigne, "LATER");
    journal
        .append(
            id,
            Some(2),
            "turn.admission_dispatched",
            json!({"admissionId":fresh}),
        )
        .unwrap();
    let before = journal.task_events(id).unwrap();
    let host = crate::HarnessHost::open(dir);
    assert_eq!(
        crate::rpc::dispatch(&host, method, params.clone()).unwrap(),
        json!(null)
    );
    assert!(crate::rpc::dispatch(&host, "harness_send", params.clone())
        .unwrap_err()
        .contains("idempotency"));
    params["expectedTurn"] = json!(2);
    assert!(crate::rpc::dispatch(&host, method, params)
        .unwrap_err()
        .contains("idempotency"));
    assert_eq!(journal.task_events(id).unwrap(), before);
}

#[test]
fn keyed_rpc_send_retries_return_the_original_result_and_reject_conflicts() {
    let f = Fixture::new();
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
        .contains("idempotency"));
    let Command::Turn(turn, TurnSource::User, Some(admission)) =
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
fn pending_turn_limits_survive_reopening_without_limiting_a_later_message() {
    let fixture = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&fixture.harness),
        dir: fixture._dir.path().join("data"),
    };
    let mut turn = Turn::goal("Limited".into());
    turn.limits = orcharness_rpc::session::TurnLimitFields {
        max_cost_usd: Some(0.25),
        max_steps: Some(3),
    };
    accept(&queue, "c", &turn);
    let recovered = reopen(&queue, "c", Turn::goal("Another".into()));
    assert_eq!(recovered[0].0.limits, turn.limits);
    assert_eq!(recovered[1].0.limits, Default::default());
}

/// B1: a keyed resume or send keeps who answers its cards through its admission; an
/// admission that never said so, an older one included, comes back unattended.
#[test]
fn attendance_survives_a_keyed_admission_and_a_missing_one_stays_unattended() {
    let fixture = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&fixture.harness),
        dir: fixture._dir.path().join("data"),
    };
    let mut pending = Turn::goal("Sent from the app".into());
    pending.attended = true;
    accept(&queue, "c", &pending);
    let mut headless = Turn::goal("Sent by orcli -p".into());
    headless.unattended = true;
    accept(&queue, "c", &headless);
    accept(&queue, "c", &Turn::goal("Sent by an older client".into()));
    let mut resume = Turn::goal("Resumed from the app".into());
    resume.attended = true;
    let recovered = reopen(&queue, "c", resume);
    let seen: Vec<_> = recovered
        .iter()
        .map(|(turn, _)| (turn.consigne.as_str(), turn.attended, turn.unattended))
        .collect();
    assert_eq!(
        seen,
        [
            ("Sent from the app", true, false),
            ("Sent by orcli -p", false, true),
            ("Sent by an older client", false, false),
            ("Resumed from the app", true, false),
        ]
    );
    // Resumed by a client nobody answers (`orcli -p`): nothing pending is attended either.
    let mut headless = Turn::goal("Resumed by orcli -p".into());
    headless.unattended = true;
    let recovered = reopen(&queue, "c", headless);
    assert!(
        recovered.iter().all(|(turn, _)| !turn.attended),
        "{:?}",
        recovered
            .iter()
            .map(|(t, _)| (&t.consigne, t.attended))
            .collect::<Vec<_>>()
    );
}

#[test]
fn pending_output_schema_is_recovered_exactly_or_the_admission_fails() {
    let fixture = Fixture::new();
    let data = fixture._dir.path().join("data");
    let queue = queue::Queue {
        harness: Arc::clone(&fixture.harness),
        dir: data.clone(),
    };
    let document = json!({
        "type":"object", "properties":{"verdict":{"type":"string","enum":["pass"]}},
        "required":["verdict"], "additionalProperties":false,
    });
    let mut turn = Turn::mail();
    turn.consigne = "Recover structured reply".into();
    turn.output_schema = Some(Box::new(
        orcharness_kernel_core::output_schema::OutputSchema::parse(document.clone()).unwrap(),
    ));
    let id = accept(&queue, "c", &turn);
    let mut recovered = reopen(&queue, "c", Turn::goal("Resume".into()));
    assert_eq!(recovered.len(), 2);
    let (turn, recovered_id) = recovered.remove(0);
    assert_eq!(recovered_id, id);
    assert_eq!(turn.output_schema.unwrap().document(), &document);
    assert!(recovered[0].0.output_schema.is_none());

    let staged = data.join("runtime-context/c/queued-turns").join(&id);
    std::fs::write(staged.join("output-schema.json"), "{}").unwrap();
    let recovered = queue.recover("c").unwrap();
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0].0.output_schema.is_none());
    assert!(!staged.exists());
    let events = fixture.harness.journal().task_events("c").unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "turn.admission_failed"
            && event.payload["admissionId"] == id
            && event.payload["reason"] == "pending outputSchema was altered"));
}

#[test]
fn keyed_rpc_concurrent_requests_preserve_only_the_admitted_attachments() {
    for identical in [false, true] {
        let f = Fixture::new();
        let data = f._dir.path().join("data");
        let root = data.join("runtime-context/c");
        orcharness_kernel_platform::private_dir(&root).unwrap();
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
        let (winner_attachments, _) = winner.persist_inputs(&root, "winner").unwrap();
        let connection = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
        connection.execute_batch("BEGIN IMMEDIATE").unwrap();
        let identity = crate::attachments::RequestIdentity {
            key_digest: "a".repeat(64),
            request_digest: "b".repeat(64),
            expected_turn: None,
            decision: None,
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
            let admitted = queue.accept_keyed("c", &turn, &losing_identity, None);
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
            assert!(result.unwrap_err().contains("idempotenc"));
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
    let f = Fixture::new();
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
            expected_turn: None,
            decision: None,
        };
        let admitted = queue.accept_keyed("c", &turn, &identity, None);
        let _ = finished.send(admitted);
    });
    let error = result
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
        .unwrap_err();
    worker.join().unwrap();
    assert!(!error.contains("idempotenc"), "{error}");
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

/// A worker of the removed cross-project feature never reopens: its resume is refused
/// before the journal records an engine change or admits the request.
#[test]
fn a_cross_project_worker_resume_is_refused_before_anything_is_journaled() {
    let dir = tempfile::tempdir().unwrap();
    let host = crate::HarnessHost::open(dir.path().join("data"));
    let journal = host.ready_ref().unwrap().harness.journal();
    journal
        .append(
            "desk-far",
            None,
            "task.created",
            json!({"repo":"/r", "worker":{"coordinator":"desk-co", "project":{"id":"p"}}}),
        )
        .unwrap();
    let request = json!({
        "taskId":"desk-far", "engine":"codex", "workers":false,
        "consigne":"hello", "attachments":[], "model":null, "effort":null,
        "fast":null, "permissionMode":null, "idempotencyKey":"resume-far"
    });
    let error = crate::rpc::dispatch(&host, "harness_resume", request).unwrap_err();
    assert!(error.contains("another project"), "{error}");
    let kinds: Vec<_> = journal
        .task_events("desk-far")
        .unwrap()
        .into_iter()
        .map(|event| event.kind)
        .collect();
    assert_eq!(kinds, ["task.created"]);
}

#[test]
fn keyed_rpc_resume_returns_the_saved_response_after_a_lost_ack_and_restart() {
    let f = Fixture::new();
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
        .accept_keyed("desk-test", &turn, &identity, Some(&response))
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
        .contains("idempotency"));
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
fn finished_commands_wake_an_idle_session() {
    // `kernel.jobs` on by default, as the session sets it up.
    let mut f = Fixture::new();
    if !f.harness.jobs_enabled() {
        return; // A backend without background commands.
    }
    f.shared.admission.lock().unwrap().job_wakes = true;
    let finished = |f: &Fixture, id: &str| {
        job_finished(f, id);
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
    // An unkeyed human turn is refused while the task runs.
    f.shared.end_turn(None);
    f.human("First").unwrap();
    assert_eq!(
        f.human("Second").unwrap_err(),
        "the task is already working"
    );
    // Turned off by the session: a finished command no longer starts a turn.
    let _ = f.consume(Duration::from_millis(200));
    f.shared.end_turn(None);
    f.harness.set_wake("c", false).unwrap();
    finished(&f, "2-1");
    assert!(f.consume(Duration::from_secs(3)).is_none());
}

#[test]
fn an_unkeyed_human_turn_is_refused_while_the_task_runs() {
    let f = Fixture::new();
    f.human("First").unwrap();
    assert_eq!(
        f.human("Second").unwrap_err(),
        "the task is already working"
    );
}

#[test]
fn a_keyed_request_survives_a_crash_with_attachments_and_stable_admission() {
    let f = Fixture::new();
    let mut turn = Turn::mail();
    turn.consigne = "Human accepted durably".into();
    turn.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "input.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    turn.permission_mode = Some(PermissionMode::Plan);
    turn.model = Some(orcharness_kernel_core::engine::ModelChoice {
        model_context: Default::default(),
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
        .send_keyed(turn, &identity())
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
    let queue = queue::Queue {
        harness: reopened_harness(&f._dir.path().join("data")),
        dir: f._dir.path().join("data"),
    };
    let mut recovered = queue.recover("c").unwrap();
    assert_eq!(recovered.len(), 1);
    let (turn, recovered_id) = recovered.remove(0);
    assert_eq!(recovered_id, id);
    assert_eq!(turn.consigne, "Human accepted durably");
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

/// Images of a keyed request wait in the durable queue as files, and the journal keeps their
/// sha256 only: never their base64, which would grow it by megabytes per message.
#[test]
fn a_keyed_request_with_images_survives_a_crash_and_the_journal_keeps_no_base64() {
    let f = Fixture::new();
    let url = crate::attachments::tests::png_url(64, 48);
    let data = url.split_once(',').unwrap().1.to_owned();
    let mut turn = Turn::mail();
    turn.consigne = "Look".into();
    turn.images = crate::attachments::decode_images(vec![crate::attachments::ImageInput {
        name: Some("capture.png".into()),
        content: url,
    }])
    .unwrap();
    let sha256 = turn.images[0].sha256.clone();
    f.machine
        .sessions
        .lock()
        .unwrap()
        .get("c")
        .unwrap()
        .send_keyed(turn, &identity())
        .unwrap();
    let events = f.harness.journal().task_events("c").unwrap();
    let accepted = events
        .iter()
        .find(|e| e.kind == "turn.queued_by_user")
        .expect("send succeeded without durable acceptance");
    assert_eq!(accepted.payload["attachments"][0]["image"], true);
    assert_eq!(
        accepted.payload["attachments"][0]["sha256"]
            .as_str()
            .unwrap()
            .len(),
        64
    );
    assert!(events
        .iter()
        .all(|e| !e.payload.to_string().contains(&data)));
    f.machine.sessions.lock().unwrap().remove("c");
    let queue = queue::Queue {
        harness: reopened_harness(&f._dir.path().join("data")),
        dir: f._dir.path().join("data"),
    };
    let (turn, id) = queue.recover("c").unwrap().remove(0);
    assert!(turn.attachments.is_empty());
    assert_eq!(turn.images.len(), 1);
    // Recoverable: its staged bytes stay.
    let staged = f
        ._dir
        .path()
        .join("data/runtime-context/c/queued-turns")
        .join(&id);
    assert!(staged.join("image-0").is_file());
    // The daemon then crashed during that turn: the next recovery finds it consumed
    // (`turn.started` committed) and deletes what it staged.
    queue
        .harness
        .journal()
        .append("c", Some(1), "turn.started", json!({"admissionId": id}))
        .unwrap();
    assert!(queue.recover("c").unwrap().is_empty());
    assert!(!staged.exists());
    assert_eq!(
        (
            turn.images[0].sha256.as_str(),
            turn.images[0].label.as_str()
        ),
        (sha256.as_str(), "capture.png")
    );
}

/// An admission recovery cannot restore (its staged file altered) is declared failed in
/// the journal first, and only then are its staged bytes deleted: when that journal write
/// fails, the bytes stay for the next recovery, which deletes them once it succeeds.
#[test]
fn recovery_deletes_the_staged_bytes_of_an_admission_it_declares_failed() {
    let f = Fixture::new();
    let mut turn = Turn::mail();
    turn.consigne = "Look".into();
    turn.images = crate::attachments::decode_images(vec![crate::attachments::ImageInput {
        name: Some("capture.png".into()),
        content: crate::attachments::tests::png_url(64, 48),
    }])
    .unwrap();
    f.machine
        .sessions
        .lock()
        .unwrap()
        .get("c")
        .unwrap()
        .send_keyed(turn, &identity())
        .unwrap();
    f.machine.sessions.lock().unwrap().remove("c");
    let data = f._dir.path().join("data");
    let queue = queue::Queue {
        harness: reopened_harness(&data),
        dir: data.clone(),
    };
    let id = queue
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .into_iter()
        .find(|e| e.kind == "turn.queued_by_user")
        .unwrap()
        .payload["admissionId"]
        .as_str()
        .unwrap()
        .to_owned();
    let staged = data.join("runtime-context/c/queued-turns").join(&id);
    std::fs::write(staged.join("image-0"), b"altered").unwrap();
    // The journal refuses the failure's entry: nothing is deleted.
    let sqlite = rusqlite::Connection::open(data.join("journal.sqlite3")).unwrap();
    sqlite
        .execute_batch(
            "CREATE TRIGGER refuse_admission_failed BEFORE INSERT ON events \
             WHEN NEW.kind = 'turn.admission_failed' BEGIN SELECT RAISE(ABORT, 'injected'); END;",
        )
        .unwrap();
    assert!(queue.recover("c").is_err());
    assert!(staged.join("image-0").is_file());
    assert!(!queue
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .iter()
        .any(|e| e.kind == "turn.admission_failed"));
    sqlite
        .execute_batch("DROP TRIGGER refuse_admission_failed;")
        .unwrap();
    assert!(queue.recover("c").unwrap().is_empty());
    assert!(queue
        .harness
        .journal()
        .task_events("c")
        .unwrap()
        .iter()
        .any(|e| e.kind == "turn.admission_failed" && e.payload["admissionId"] == id.as_str()));
    assert!(!staged.exists());
}

#[test]
fn a_resume_is_admitted_before_recovered_turns_and_survives_a_second_crash_once() {
    let f = Fixture::new();
    let data = f._dir.path().join("data");
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: data.clone(),
    };
    let mut older = Turn::mail();
    older.consigne = "Previously queued human request".into();
    let older_id = accept(&queue, "c", &older);
    let mut resume = Turn::mail();
    resume.consigne = "New resume instruction".into();
    resume.attachments = crate::attachments::decode(vec![crate::attachments::AttachmentInput {
        name: "resume.txt".into(),
        content: "data:text/plain;base64,aGk=".into(),
    }])
    .unwrap();
    // This is the reopen path Session::spawn runs before starting its session thread.
    let initial = reopen(&queue, "c", resume);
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
    let queue = queue::Queue {
        harness: reopened_harness(&data),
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

/// An unkeyed resume (orcli sends none) is not journaled before the recovered
/// turns: its mode still bounds them, so an older Full request runs read-only.
#[test]
fn an_unkeyed_resume_in_plan_mode_bounds_the_turns_recovered_before_it() {
    let f = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut older = Turn::mail();
    older.consigne = "Older request with every right".into();
    older.permission_mode = Some(PermissionMode::Full);
    let older_id = accept(&queue, "c", &older);
    let mut unmoded = Turn::mail();
    unmoded.consigne = "Older request in the task's mode".into();
    let unmoded_id = accept(&queue, "c", &unmoded);
    let mut resume = Turn::mail();
    resume.consigne = "Resume, read only".into();
    resume.permission_mode = Some(PermissionMode::Plan);
    let initial = queue.reopen("c", resume).unwrap();
    let modes: Vec<_> = initial
        .iter()
        .map(|(turn, id)| (id.clone(), turn.permission_mode))
        .collect();
    assert_eq!(
        modes,
        [
            (Some(older_id), Some(PermissionMode::Plan)),
            (Some(unmoded_id), Some(PermissionMode::Plan)),
            (None, Some(PermissionMode::Plan)),
        ]
    );
}

#[test]
fn a_failed_full_admission_is_terminal_and_reopen_preserves_later_plan() {
    let f = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut a = Turn::mail();
    a.consigne = "A: fails model preparation".into();
    a.permission_mode = Some(PermissionMode::Full);
    a.model = Some(orcharness_kernel_core::engine::ModelChoice {
        model: Some("invalid".into()),
        ..Default::default()
    });
    let a_id = accept(&queue, "c", &a);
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
    let b_id = accept(&queue, "c", &b);
    journal
        .append("c", None, "task.mode_changed", json!({"to":"plan"}))
        .unwrap();
    journal
        .append("c", Some(1), "turn.started", json!({"admissionId":b_id}))
        .unwrap();
    journal
        .append("c", Some(1), "turn.finished", json!({}))
        .unwrap();
    // Reopening uses the current journaled mode; absent resume mode does not change it.
    let mut resume = Turn::mail();
    resume.consigne = "Resume without changing mode".into();
    let queue = queue::Queue {
        harness: reopened_harness(&f._dir.path().join("data")),
        dir: f._dir.path().join("data"),
    };
    let recovered = reopen(&queue, "c", resume);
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

/// A pending Full request, then Plan and Full journaled after its admission (two resumes
/// stopped before it started): it never runs wider than any of them, Plan, not the last.
#[test]
fn a_pending_request_stays_under_every_mode_journaled_after_it() {
    let f = Fixture::new();
    let queue = queue::Queue {
        harness: Arc::clone(&f.harness),
        dir: f._dir.path().join("data"),
    };
    let mut full = Turn::mail();
    full.consigne = "Older Full request".into();
    full.permission_mode = Some(PermissionMode::Full);
    let id = accept(&queue, "c", &full);
    for to in ["plan", "full"] {
        f.harness
            .journal()
            .append("c", None, "task.mode_changed", json!({ "to": to }))
            .unwrap();
    }
    let recovered = queue.recover("c").unwrap();
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].1, id);
    assert_eq!(recovered[0].0.permission_mode, Some(PermissionMode::Plan));
}

#[test]
fn recovered_options_never_override_a_later_choice_including_resume() {
    for later_completed in [false, true] {
        let f = Fixture::new();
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
        a.model = Some(orcharness_kernel_core::engine::ModelChoice {
            model: Some("old".into()),
            ..Default::default()
        });
        accept(&queue, "c", &a);
        let mut b = Turn::mail();
        b.consigne = "Newer choice".into();
        b.permission_mode = Some(PermissionMode::Plan);
        b.model = Some(orcharness_kernel_core::engine::ModelChoice {
            model: Some("new".into()),
            ..Default::default()
        });
        if later_completed {
            let b_id = accept(&queue, "c", &b);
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
        let recovered = reopen(&queue, "c", b);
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
fn recovery_rejects_corrupted_staged_attachment_without_running_it() {
    let f = Fixture::new();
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
    let id = accept(&queue, "c", &turn);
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
            && event.payload.to_string().contains("altered")
    }));
    assert!(!events.iter().any(|event| event.kind == "turn.started"));
    assert!(queue.recover("c").unwrap().is_empty());
}

#[test]
fn recovery_does_not_borrow_a_later_grant_or_block_on_a_missing_attachment() {
    let f = Fixture::new();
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
    let broken_id = accept(&queue, "c", &broken);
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
    let plan_id = accept(&queue, "c", &plan);
    let mut resume = Turn::mail();
    resume.consigne = "New instruction".into();
    resume.permission_mode = Some(PermissionMode::Full);
    let recovered = reopen(&queue, "c", resume);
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
