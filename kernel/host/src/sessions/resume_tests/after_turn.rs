//! A guarded reopen is a new human admission. Replaying a receipt must
//! never launch a provider, even if the host went away before dispatch.
use super::*;
use crate::rpc::{dispatch, request_identity};
use crate::session::queue::Queue;
use orcharness_kernel_store::journal::Event;
use orcharness_rpc::session::ResumeAfterTurn;
use serde_json::Value;

const METHOD: &str = "harness_resume_after_turn";
const ID: &str = "desk-ssh-return";

fn request(repo: &Path) -> Value {
    json!({
        "taskId": ID, "repo": repo, "engine": "opencode",
        "expectedCreated": 1, "expectedCreatedMs": 10, "expectedTurn": 1,
        "expectedStartedSeq": 3, "expectedLastSeq": 4,
        "attended": true, "permissionMode": "auto",
        "consigne": "PRUNE", "idempotencyKey": "ssh-resume-once"
    })
}

fn message() -> Turn {
    Turn {
        consigne: "PRUNE".into(),
        attended: true,
        permission_mode: Some(PermissionMode::Auto),
        ..Turn::mail()
    }
}

fn queue(host: &HarnessHost) -> Queue {
    let ready = host.ready_ref().unwrap();
    Queue {
        harness: Arc::clone(&ready.harness),
        dir: ready.data_dir.clone(),
    }
}

/// Real journal and private history directory, with no checkout or engine.
fn project(host: &HarnessHost, repo: &Path) -> Value {
    std::fs::create_dir(repo).unwrap();
    let repo = orcharness_kernel_platform::canonicalize(repo).unwrap();
    let ready = host.ready_ref().unwrap();
    let history = orcharness_kernel_core::harness::folder_history(&ready.data_dir, &repo).unwrap();
    std::fs::create_dir_all(&history).unwrap();
    let journal = ready.harness.journal();
    let birth = journal
        .append(
            ID,
            None,
            "task.created",
            json!({
                "repo":repo, "worktree":repo, "inPlace":true, "gitDir":history,
                "instance":"opencode", "worker":null, "account":null, "commonDir":null,
                "permissionMode":"auto", "flags":{"engine.sandbox":{"on":true}},
                "sandbox":orcharness_kernel_sandbox::backend().unwrap_or("landlock")
            }),
        )
        .unwrap();
    journal
        .append(
            ID,
            None,
            "engine.opencode.isolation",
            json!({"isolation":"kernel"}),
        )
        .unwrap();
    let mut call = request(&repo);
    call["expectedCreated"] = json!(birth.seq);
    call["expectedCreatedMs"] = json!(birth.ts_ms);
    call
}

fn closed(host: &HarnessHost, repo: &Path) -> Value {
    let mut call = project(host, repo);
    let journal = host.ready_ref().unwrap().harness.journal();
    for n in 1..=4 {
        let start = journal
            .append(ID, Some(n), "turn.started", json!({}))
            .unwrap();
        journal
            .append(ID, Some(n), "turn.finished", json!({}))
            .unwrap();
        call["expectedStartedSeq"] = json!(start.seq);
    }
    let end = journal.append(ID, None, "task.closed", json!({})).unwrap();
    call["expectedTurn"] = json!(4);
    call["expectedLastSeq"] = json!(end.seq);
    call
}

/// Sequence observed on OpenCode after stopping turn 6. The engine exits
/// after the terminal event, before this host has had time to close the task.
fn interrupted(host: &HarnessHost, repo: &Path, first: bool) -> Value {
    let mut call = project(host, repo);
    let queue = queue(host);
    let journal = queue.harness.journal();
    journal
        .append(ID, None, "session.engine_ready", json!({}))
        .unwrap();
    journal
        .append(ID, None, "session.start_admitted", json!({}))
        .unwrap();
    let turn = if first { 1 } else { 6 };
    for n in 1..turn {
        journal
            .append(ID, Some(n), "turn.started", json!({}))
            .unwrap();
        journal
            .append(ID, Some(n), "turn.finished", json!({}))
            .unwrap();
    }
    let mut payload = json!({});
    if !first {
        let previous = json!({"taskId":ID, "idempotencyKey":"previous", "consigne":"WAIT"});
        let key = request_identity("harness_send", &previous)
            .unwrap()
            .unwrap();
        let old = Turn {
            consigne: "WAIT".into(),
            ..message()
        };
        let (id, _) = queue.accept_keyed(ID, &old, &key, None).unwrap();
        payload = json!({"admissionId":id, "admissionPending":true});
    }
    let start = journal
        .append(ID, Some(turn), "turn.started", payload)
        .unwrap();
    if !first {
        journal
            .append(
                ID,
                Some(turn),
                "turn.admission_dispatched",
                json!({
                    "admissionId": start.payload["admissionId"]
                }),
            )
            .unwrap();
    }
    for kind in [
        "turn.prompt_accepted",
        "engine.opencode.tool",
        "budget.inference_settled",
        "checkpoint.created",
    ] {
        journal.append(ID, Some(turn), kind, json!({})).unwrap();
    }
    journal
        .append(
            ID,
            Some(turn),
            "turn.failed",
            json!({"reason":"interrupted"}),
        )
        .unwrap();
    let last = journal
        .append(ID, None, "task.engine_exited", json!({}))
        .unwrap();
    call["expectedTurn"] = json!(turn);
    call["expectedStartedSeq"] = json!(start.seq);
    call["expectedLastSeq"] = json!(last.seq);
    call
}

fn check(host: &HarnessHost, call: &Value, events: &[Event]) -> Result<(), String> {
    let call: ResumeAfterTurn = serde_json::from_value(call.clone()).unwrap();
    call.validate()?;
    check_resume_after_turn(
        &call,
        &host.ready_ref().unwrap().data_dir,
        EngineChoice::parse(&call.engine)?,
        orcharness_kernel_sandbox::backend().unwrap_or("landlock"),
        events,
    )
}

#[test]
fn guarded_resume_is_advertised_only_by_a_ready_host() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().into());
    let status = dispatch(&host, "harness_status", Value::Null).unwrap();
    assert_eq!(status["available"], true);
    if status["sandbox"].is_string()
        && status["sandboxReason"].is_null()
        && status["engineSandbox"] == true
    {
        assert_eq!(status["resumeAfterTurnProtocol"], 1);
    } else {
        assert!(status.get("resumeAfterTurnProtocol").is_none());
    }
    let unavailable = HarnessHost::unavailable("not ready");
    let status = dispatch(&unavailable, "harness_status", Value::Null).unwrap();
    assert!(status.get("resumeAfterTurnProtocol").is_none());
}

#[test]
fn guarded_resume_replays_a_durable_receipt_without_dispatching_a_second_turn() {
    let data = tempfile::tempdir().unwrap();
    let repo = data.path().join("project");
    let open = || HarnessHost::open(data.path().join("data"));
    let call;
    {
        let host = open();
        call = closed(&host, &repo);
        let queue = queue(&host);
        check(
            &host,
            &call,
            &queue.harness.journal().task_events(ID).unwrap(),
        )
        .unwrap();
        let key = request_identity(METHOD, &call).unwrap().unwrap();
        let expected = call["expectedLastSeq"].as_i64().unwrap();
        assert!(queue
            .accept_after_turn(ID, &message(), &key, expected)
            .unwrap());
        assert!(!queue
            .accept_after_turn(ID, &message(), &key, expected)
            .unwrap());
        let event = queue.lookup_event(ID, &key).unwrap().unwrap();
        assert_eq!(event.payload["idempotencyKeyDigest"], key.key_digest);
        assert_eq!(event.payload["permissionMode"], "auto");
        assert_eq!(event.payload["attended"], true);
        assert!(event.payload.get("idempotencyKey").is_none());
        let recovered = queue.recover(ID).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].0.consigne, "PRUNE");
        assert_eq!(recovered[0].0.permission_mode, Some(PermissionMode::Auto));
        assert!(recovered[0].0.attended);
        let other_method = request_identity("harness_resume", &call).unwrap().unwrap();
        assert!(queue.lookup(ID, &other_method).is_err());
    }
    let host = open();
    let events = || {
        host.ready_ref()
            .unwrap()
            .harness
            .journal()
            .task_events(ID)
            .unwrap()
    };
    let before = events().len();
    assert_eq!(dispatch(&host, METHOD, call.clone()).unwrap(), Value::Null);
    let mut changed = call.clone();
    changed["consigne"] = json!("MELON");
    assert!(dispatch(&host, METHOD, changed).is_err());
    assert_eq!(events().len(), before);
    let queue = queue(&host);
    let id = queue.recover(ID).unwrap().pop().unwrap().1;
    let journal = queue.harness.journal();
    journal
        .append(
            ID,
            Some(5),
            "turn.started",
            json!({"admissionId":id, "admissionPending":true}),
        )
        .unwrap();
    journal
        .append(
            ID,
            Some(5),
            "turn.admission_dispatched",
            json!({"admissionId":id}),
        )
        .unwrap();
    let before = events();
    assert_eq!(dispatch(&host, METHOD, call).unwrap(), Value::Null);
    assert!(queue.recover(ID).unwrap().is_empty());
    assert_eq!(events(), before);
    assert!(host.sessions().unwrap().is_empty());
}

#[test]
fn guarded_resume_rejects_stale_requests_and_unknown_rights_before_admission() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let call = closed(&host, &data.path().join("project"));
    let queue = queue(&host);
    let journal = queue.harness.journal();
    let before = journal.task_events(ID).unwrap();
    check(&host, &call, &before).unwrap();
    for (field, value) in [
        ("expectedTurn", json!(3)),
        ("expectedCreated", json!(78)),
        ("expectedCreatedMs", json!(3)),
        ("expectedStartedSeq", json!(4)),
        (
            "expectedLastSeq",
            json!(call["expectedLastSeq"].as_i64().unwrap() + 1),
        ),
        ("expectedConversationRevision", json!(null)),
        ("expectedConversationRevision", json!(0)),
        ("engine", json!("codex")),
        ("repo", json!("other")),
        ("account", json!("default")),
        ("instance", json!("opencode")),
        ("workers", json!(false)),
        ("codeMode", json!(true)),
        ("permissionMode", json!("plan")),
        ("permissionMode", json!("full")),
        ("attended", json!(false)),
        ("consigne", json!(" ")),
        ("idempotencyKey", json!(" ")),
        ("attachments", json!([])),
    ] {
        let mut bad = call.clone();
        bad[field] = value;
        assert!(dispatch(&host, METHOD, bad).is_err(), "{field}");
    }
    for field in call.as_object().unwrap().keys() {
        let mut bad = call.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(dispatch(&host, METHOD, bad).is_err(), "missing {field}");
    }
    assert!(dispatch(&host, METHOD, json!([])).is_err());
    assert_eq!(journal.task_events(ID).unwrap(), before);
    assert!(host.sessions().unwrap().is_empty());
}

#[test]
fn guarded_resume_checks_the_original_engine_placement_and_finished_turn() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let repo = data.path().join("project");
    let call = closed(&host, &repo);
    let events = queue(&host).harness.journal().task_events(ID).unwrap();
    check(&host, &call, &events).unwrap();
    for (field, value) in [
        ("account", json!("other")),
        ("instance", json!("custom")),
        ("permissionMode", json!("plan")),
        ("sandbox", json!("host")),
        ("flags", json!({"engine.sandbox":{"on":false}})),
        ("inPlace", json!(false)),
        ("worker", json!({"coordinator":"parent"})),
        ("worktreeReader", json!({})),
        ("system", json!({})),
        ("gitDir", json!("elsewhere")),
        ("worktree", json!("elsewhere")),
        ("extraDirectories", json!(["other"])),
        ("forkedFrom", json!({"task":"other"})),
    ] {
        let mut bad = events.clone();
        bad[0].payload[field] = value;
        assert!(check(&host, &call, &bad).is_err(), "{field}");
    }
    for engine in ["claude", "codex"] {
        let mut bound = events.clone();
        let mut other = call.clone();
        other["engine"] = json!(engine);
        bound[0].payload["instance"] = json!(engine);
        bound[0].payload["account"] = json!("default");
        bound[1].kind = format!("engine.{engine}.isolation");
        check(&host, &other, &bound).unwrap();
    }
    let mut bad = events.clone();
    bad[1].payload["isolation"] = json!("native");
    assert!(check(&host, &call, &bad).is_err());
    let mut bad = events.clone();
    bad[9].kind = "turn.failed".into();
    assert!(check(&host, &call, &bad).is_err());
    let mut bad = events.clone();
    bad[8].turn = Some(3);
    assert!(check(&host, &call, &bad).is_err());
    let mut bad = events.clone();
    bad[6].turn = Some(4);
    assert!(check(&host, &call, &bad).is_err());
    std::fs::rename(repo, data.path().join("moved")).unwrap();
    assert!(check(&host, &call, &events).is_err());
}

#[test]
fn guarded_resume_rechecks_the_sequence_and_never_plays_an_older_admission() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let mut call = closed(&host, &data.path().join("project"));
    let queue = queue(&host);
    let journal = queue.harness.journal();
    check(&host, &call, &journal.task_events(ID).unwrap()).unwrap();
    let key = request_identity(METHOD, &call).unwrap().unwrap();
    let expected = call["expectedLastSeq"].as_i64().unwrap();
    // A second client changed the task after the observation.
    journal
        .append(ID, None, "task.archive_set", json!({"archived":true}))
        .unwrap();
    assert!(queue
        .accept_after_turn(ID, &message(), &key, expected)
        .is_err());
    assert!(dispatch(&host, METHOD, call.clone()).is_err());
    assert!(queue.lookup(ID, &key).unwrap().is_none());
    journal
        .append(ID, None, "task.archive_set", json!({"archived":false}))
        .unwrap();
    let waiting = journal
        .append(ID, None, "turn.queued_by_user", json!({"admissionId":"a1"}))
        .unwrap();
    call["expectedLastSeq"] = json!(waiting.seq);
    let key = request_identity(METHOD, &call).unwrap().unwrap();
    let before = journal.task_events(ID).unwrap();
    assert!(queue
        .accept_after_turn(ID, &message(), &key, waiting.seq)
        .is_err());
    assert_eq!(journal.task_events(ID).unwrap(), before);
}

#[test]
fn guarded_resume_needs_a_settled_task_even_when_the_approver_restarted() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let mut call = closed(&host, &data.path().join("project"));
    let queue = queue(&host);
    let journal = queue.harness.journal();
    for (open, close, answer) in [
        (
            "permission.card",
            "permission.decided",
            json!({"cardId":"one"}),
        ),
        (
            "project.trust_asked",
            "project.trusted",
            json!({"cardId":"one"}),
        ),
        (
            "question.asked",
            "question.answered",
            json!({"questionId":"one"}),
        ),
        (
            "kernel.job_started",
            "kernel.job_finished",
            json!({"id":"one"}),
        ),
    ] {
        journal.append(ID, None, open, json!({"id":"one"})).unwrap();
        let unrelated = journal
            .append(
                ID,
                None,
                close,
                json!({"id":"other","cardId":"other","questionId":"other"}),
            )
            .unwrap();
        call["expectedLastSeq"] = json!(unrelated.seq);
        let before = journal.task_events(ID).unwrap();
        assert!(check(&host, &call, &before).is_err(), "{open}");
        assert!(dispatch(&host, METHOD, call.clone()).is_err());
        assert_eq!(journal.task_events(ID).unwrap(), before);
        let done = journal.append(ID, None, close, answer).unwrap();
        call["expectedLastSeq"] = json!(done.seq);
        check(&host, &call, &journal.task_events(ID).unwrap()).unwrap();
    }
}

#[test]
fn guarded_resume_does_not_inherit_a_changed_mode_engine_or_newer_work() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let mut call = closed(&host, &data.path().join("project"));
    let queue = queue(&host);
    let journal = queue.harness.journal();
    let before = journal.task_events(ID).unwrap();
    let newest = journal
        .append(ID, None, "task.title_set", json!({"title":"notes"}))
        .unwrap();
    let events = journal.task_events(ID).unwrap();
    assert!(check(&host, &call, &events).is_err());
    call["expectedLastSeq"] = json!(newest.seq);
    check(&host, &call, &events).unwrap();
    for (kind, payload) in [
        ("task.mode_changed", json!({"to":"plan"})),
        ("task.mode_changed", json!({"to":"full"})),
        (
            "task.engine_changed",
            json!({"to":"opencode","toInstance":"opencode"}),
        ),
        ("task.workers", json!({"enabled":true})),
        ("task.archive_set", json!({"archived":true})),
        ("checkpoint.restored", json!({})),
        ("task.reopened", json!({})),
        ("turn.interrupted", json!({})),
        ("turn.started", json!({})),
        ("plan.proposed", json!({})),
        ("user.shell_requested", json!({})),
    ] {
        let mut changed = before.clone();
        changed.push(Event {
            kind: kind.into(),
            payload,
            ..newest.clone()
        });
        assert!(check(&host, &call, &changed).is_err(), "{kind}");
    }
    let started = journal
        .append(ID, Some(5), "turn.started", json!({}))
        .unwrap();
    call["expectedLastSeq"] = json!(started.seq);
    let before = journal.task_events(ID).unwrap();
    assert!(dispatch(&host, METHOD, call).is_err());
    assert_eq!(journal.task_events(ID).unwrap(), before);
}

#[test]
fn guarded_resume_admits_only_one_of_two_messages_at_the_same_sequence() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let mut call = closed(&host, &data.path().join("project"));
    let first = request_identity(METHOD, &call).unwrap().unwrap();
    call["idempotencyKey"] = json!("second-client");
    let second = request_identity(METHOD, &call).unwrap().unwrap();
    let expected = call["expectedLastSeq"].as_i64().unwrap();
    let queue = queue(&host);
    let start = std::sync::Barrier::new(2);
    let admit = |key| {
        start.wait();
        queue.accept_after_turn(ID, &message(), key, expected)
    };
    let pair = std::thread::scope(|scope| {
        let a = scope.spawn(|| admit(&first));
        let b = admit(&second);
        [a.join().unwrap(), b]
    });
    assert_eq!(pair.iter().filter(|r| matches!(r, Ok(true))).count(), 1);
    assert_eq!(pair.iter().filter(|r| r.is_err()).count(), 1);
    let events = queue.harness.journal().task_events(ID).unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn.queued_by_user")
            .count(),
        1
    );
    assert_eq!(queue.recover(ID).unwrap().len(), 1);
}

#[test]
fn guarded_resume_interrupted_sixth_turn_never_requeues_the_previous_message() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let call = interrupted(&host, &data.path().join("project"), false);
    let queue = queue(&host);
    let events = queue.harness.journal().task_events(ID).unwrap();
    assert!(queue.recover(ID).unwrap().is_empty());
    check(&host, &call, &events).unwrap();
    let key = request_identity(METHOD, &call).unwrap().unwrap();
    let last = call["expectedLastSeq"].as_i64().unwrap();
    assert!(queue.accept_after_turn(ID, &message(), &key, last).unwrap());
    assert_eq!(dispatch(&host, METHOD, call).unwrap(), Value::Null);
    let next = queue.recover(ID).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].0.consigne, "PRUNE");
}

#[test]
fn guarded_resume_interrupted_first_turn_needs_its_own_start_receipt() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let call = interrupted(&host, &data.path().join("project"), true);
    let events = queue(&host).harness.journal().task_events(ID).unwrap();
    check(&host, &call, &events).unwrap();
    for kind in [
        "session.start_no_turn",
        "session.start_failed",
        "task.reopened",
        "task.closed",
        "turn.queued_by_user",
        "turn.admission_dispatched",
        "session.start_admitted",
    ] {
        let mut bad = events.clone();
        let open = bad
            .iter_mut()
            .find(|e| e.kind == "session.engine_ready")
            .unwrap();
        open.kind = kind.into();
        open.payload = json!({});
        assert!(check(&host, &call, &bad).is_err(), "{kind}");
    }
    for kind in ["turn.prompt_accepted", "session.start_admitted"] {
        let mut bad = events.clone();
        bad.retain(|e| e.kind != kind);
        assert!(check(&host, &call, &bad).is_err(), "missing {kind}");
    }
}

fn last<'a>(events: &'a mut [Event], kind: &str) -> &'a mut Event {
    events.iter_mut().rfind(|e| e.kind == kind).unwrap()
}

#[test]
fn guarded_resume_interrupted_requires_one_ordered_distribution_and_one_terminal_event() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let call = interrupted(&host, &data.path().join("project"), false);
    let events = queue(&host).harness.journal().task_events(ID).unwrap();
    check(&host, &call, &events).unwrap();
    for kind in [
        "turn.queued_by_user",
        "turn.admission_dispatched",
        "turn.prompt_accepted",
        "turn.failed",
    ] {
        let mut bad = events.clone();
        bad.retain(|e| e.kind != kind);
        assert!(check(&host, &call, &bad).is_err(), "missing {kind}");
        let mut bad = events.clone();
        let original = last(&mut bad, kind).clone();
        let copy = last(&mut bad, "engine.opencode.tool");
        copy.kind = original.kind;
        copy.payload = original.payload;
        copy.turn = original.turn;
        assert!(check(&host, &call, &bad).is_err(), "duplicate {kind}");
    }
    for (kind, field, value) in [
        ("turn.queued_by_user", "admissionId", json!("another")),
        ("turn.started", "admissionId", json!("")),
        ("turn.started", "admissionPending", json!(false)),
        (
            "turn.admission_dispatched",
            "admissionId",
            json!("different"),
        ),
        ("turn.failed", "reason", json!("budget")),
        ("turn.failed", "reason", Value::Null),
    ] {
        let mut bad = events.clone();
        last(&mut bad, kind).payload[field] = value;
        assert!(check(&host, &call, &bad).is_err(), "{kind} {field}");
    }
    for kind in [
        "turn.admission_dispatched",
        "turn.prompt_accepted",
        "turn.failed",
    ] {
        let mut bad = events.clone();
        last(&mut bad, kind).turn = Some(5);
        assert!(check(&host, &call, &bad).is_err(), "wrong turn on {kind}");
    }
    let mut bad = events.clone();
    let dispatch = last(&mut bad, "turn.admission_dispatched");
    let payload = std::mem::replace(&mut dispatch.payload, json!({}));
    dispatch.kind = "turn.prompt_accepted".into();
    let early = last(&mut bad, "turn.prompt_accepted");
    early.kind = "turn.admission_dispatched".into();
    early.payload = payload;
    assert!(check(&host, &call, &bad).is_err(), "early acceptance");
    let mut bad = events.clone();
    last(&mut bad, "turn.failed").kind = "turn.interrupted".into();
    assert!(check(&host, &call, &bad).is_err(), "crash marker");
    for kind in [
        "turn.admission_failed",
        "engine.execution_unconfirmed",
        "turn.interrupted",
        "turn.finished",
        "permission.card",
        "question.asked",
        "kernel.job_started",
    ] {
        let mut bad = events.clone();
        let other = last(&mut bad, "engine.opencode.tool");
        other.kind = kind.into();
        other.payload = json!({"id":"pending"});
        assert!(check(&host, &call, &bad).is_err(), "{kind}");
    }
}

#[test]
fn guarded_resume_interrupted_never_assumes_a_running_cell_has_ended() {
    let data = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(data.path().join("data"));
    let call = interrupted(&host, &data.path().join("project"), false);
    let mut events = queue(&host).harness.journal().task_events(ID).unwrap();
    let requested = last(&mut events, "engine.opencode.tool");
    requested.kind = "tool.requested".into();
    requested.payload = json!({"name":"run_code","toolId":"cell"});
    assert!(check(&host, &call, &events).is_err());
    let execution = last(&mut events, "budget.inference_settled");
    execution.kind = "kernel.exec".into();
    execution.payload = json!({"toolId":"cell"});
    assert!(check(&host, &call, &events).is_err());
    let result = last(&mut events, "checkpoint.created");
    result.kind = "kernel.result".into();
    result.payload = json!({"toolId":"cell","outcome":{"status":"interrupted"}});
    check(&host, &call, &events).unwrap();
    for payload in [
        json!({"toolId":"other","outcome":{"status":"interrupted"}}),
        json!({"toolId":"cell","outcome":{"status":"running"}}),
        json!({"toolId":"cell"}),
    ] {
        let mut bad = events.clone();
        last(&mut bad, "kernel.result").payload = payload;
        assert!(check(&host, &call, &bad).is_err());
    }
    let mut bad = events;
    last(&mut bad, "kernel.result").turn = Some(5);
    assert!(check(&host, &call, &bad).is_err());
}
