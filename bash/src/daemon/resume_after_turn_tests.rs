use super::*;
use orcharness_rpc::methods::RESUME_AFTER_TURN;

const ID: &str = "desk-after-turn";

fn open(data: &Path) -> Arc<Daemon> {
    Arc::new(Daemon {
        org: Default::default(),
        data: data.to_owned(),
        state: Mutex::new(read_sessions(data).unwrap()),
        settled: Condvar::new(),
        ending: AtomicBool::new(false),
    })
}

fn closed() -> (tempfile::TempDir, Arc<Daemon>, Value) {
    let guard = tempfile::tempdir().unwrap();
    let parent = guard.path().canonicalize().unwrap();
    let data = parent.join("data");
    let project = parent.join("project");
    let runs = data.join("f447ff83-366b-4d19-afd0-da7a416763ad");
    fs::create_dir_all(&runs).unwrap();
    fs::create_dir(&project).unwrap();
    fs::create_dir(runs.join("opencode")).unwrap();
    fs::write(runs.join("opencode/session"), "ses_Target").unwrap();
    let record = json!({
        "taskId": ID, "created": 1, "createdMs": 1000, "engine": "opencode",
        "folder": project, "origin": project, "folderIdentity": files::fingerprint(&project).unwrap(),
        "nativeId": runs.file_name().unwrap().to_str().unwrap(), "mode": "auto",
        "turns": 1, "resumable": true, "model": "chosen",
        "entries": [message("user", 1, "first"), interrupted(1)],
        "turnEvents": [
            {"taskId":ID, "seq":4, "turn":1, "kind":"turn.started", "tsMs":1100,
             "payload":{"consigne":"first", "repo":project}},
            {"taskId":ID, "seq":6, "turn":1, "kind":"turn.interrupted", "tsMs":1200,
             "payload":{"startedSeq":4}}
        ], "usage": [{"taskId":ID, "seq":5, "turn":1, "kind":"tool.requested", "tsMs":1150,
             "payload":{"name":"bash"}}]
    });
    fs::write(runs.join("session.json"), record.to_string()).unwrap();
    let params = json!({
        "taskId":ID, "engine":"opencode", "repo":project, "permissionMode":"auto",
        "attended":true, "consigne":"next", "idempotencyKey":"continued",
        "expectedCreated":1, "expectedCreatedMs":1000, "expectedTurn":1,
        "expectedStartedSeq":4, "expectedLastSeq":6
    });
    (guard, open(&data), params)
}

fn request(daemon: &Arc<Daemon>, method: &str, params: &Value) -> Answer {
    let writer = Arc::new(Writer::new(Output::Stdio(tempfile::tempfile().unwrap())));
    daemon.request(method, params, &writer)
}

fn check(daemon: &Daemon, params: &Value) -> Result<Option<String>, String> {
    let call: ResumeAfterTurn = serde_json::from_value(params.clone()).unwrap();
    call.validate().unwrap();
    daemon.resume_after_turn(&daemon.state.lock().unwrap(), &call)
}

#[test]
fn closed_interrupted_turn_and_following_title_use_the_actual_task_journal() {
    let (_guard, daemon, mut params) = closed();
    let latest = || {
        let state = daemon.state.lock().unwrap();
        journal(&state, &json!({"taskId":ID, "limit":1})).unwrap()[0].clone()
    };
    assert_eq!(latest()["kind"], "turn.interrupted");
    assert_eq!(latest()["seq"], params["expectedLastSeq"]);
    for kind in ["turn.interrupted", "turn.finished", "turn.failed"] {
        daemon
            .state
            .lock()
            .unwrap()
            .sessions
            .get_mut(ID)
            .unwrap()
            .turn_events[1]["kind"] = json!(kind);
        assert_eq!(
            check(&daemon, &params),
            Ok(Some(thread_proof("ses_Target")))
        );
    }
    {
        let mut state = daemon.state.lock().unwrap();
        // Other sessions can be much further ahead. Only this task matters.
        state.sequence = 200;
        let s = state.sessions.get_mut(ID).unwrap();
        s.usage.push(json!({"taskId":ID, "turn":1, "kind":"budget.usage", "seq":61, "payload":{"source":"session_title"}}));
    }
    assert_eq!(latest()["seq"], 61);
    assert!(check(&daemon, &params).is_err());
    params["expectedLastSeq"] = latest()["seq"].clone();
    assert!(check(&daemon, &params).is_ok());
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut(ID)
        .unwrap()
        .turn_events
        .push(json!({"taskId":ID, "turn":1, "kind":"task.title_set", "seq":62}));
    assert!(check(&daemon, &params).is_err());
    params["expectedLastSeq"] = latest()["seq"].clone();
    assert!(check(&daemon, &params).is_ok());
}

#[test]
fn stale_requests_and_unsupported_fields_are_refused_before_admission() {
    let (_guard, daemon, params) = closed();
    let runs = daemon.state.lock().unwrap().sessions[ID].runs.clone();
    let before = fs::read(runs.join("session.json")).unwrap();
    for (field, wrong) in [
        ("expectedTurn", json!(2)),
        ("expectedCreated", json!(2)),
        ("expectedCreatedMs", json!(1001)),
        ("expectedStartedSeq", json!(3)),
        ("expectedLastSeq", json!(5)),
        ("expectedConversationRevision", json!(0)),
        ("permissionMode", json!("plan")),
        ("attended", json!(false)),
        ("repo", json!("/other")),
        ("engine", json!("codex")),
        ("account", json!("cli")),
        ("instance", json!("opencode")),
        ("workers", json!(false)),
        ("codeMode", json!(false)),
        ("attachments", json!([])),
        ("idempotencyKey", json!("")),
    ] {
        let mut stale = params.clone();
        stale[field] = wrong;
        let err = request(&daemon, RESUME_AFTER_TURN, &stale).unwrap_err();
        assert!(!err.contains("unknown method"), "{field}");
    }
    for method in ["harness_resume", "harness_send"] {
        assert!(
            request(&daemon, method, &params)
                .unwrap_err()
                .contains(RESUME_AFTER_TURN)
        );
    }
    assert_eq!(fs::read(runs.join("session.json")).unwrap(), before);
    assert!(!runs.join("2.txt").exists());
    assert!(!runs.join("skills").exists());
    assert!(check(&daemon, &params).is_ok());
}

#[test]
fn only_the_proven_closed_task_and_a_single_matching_end_are_eligible() {
    let (_guard, daemon, params) = closed();
    let cases: &[fn(&mut Session)] = &[
        |s| s.state = "idle",
        |s| s.state = "running",
        |s| s.managed = Some(json!({})),
        |s| s.base = Some("commit".into()),
        |s| s.origin = PathBuf::new(),
        |s| s.folder_identity = None,
        |s| s.mode = Some("plan".into()),
        |s| s.mode = Some("full".into()),
        |s| s.mode = None,
        |s| s.code_mode = true,
        |s| s.login.account = Some("other".into()),
        |s| s.login.home = Some(s.runs.clone()),
        |s| s.active_handoff = Some("from another thread".into()),
        |s| s.resumable = false,
        |s| s.native_id = "00000000-0000-0000-0000-000000000001".into(),
        |s| s.history.blocked = true,
        |s| s.history.pending = true,
        |s| s.entries.clear(),
        |s| s.entries[0]["turn"] = json!(2),
        |s| s.turn_events[0]["payload"]["repo"] = json!("/other"),
        |s| s.turn_events[0]["payload"]["conversationHistoryRevision"] = json!(0),
        |s| s.turn_events[1]["payload"]["startedSeq"] = json!(5),
        |s| s.turn_events[1]["taskId"] = json!("elsewhere"),
        |s| s.turn_events[1]["turn"] = json!(2),
        |s| s.turn_events[1]["kind"] = json!("tool.requested"),
        |s| s.turn_events.push(s.turn_events[0].clone()),
        |s| s.turn_events.push(s.turn_events[1].clone()),
        |s| s.usage[0]["seq"] = json!(6),
        |s| s.usage[0]["seq"] = json!(4),
        |s| s.usage[0]["kind"] = json!("conversation.edited"),
        |s| s.usage[0]["kind"] = json!("task.engine_changed"),
        |s| s.usage[0]["kind"] = json!("conversation.forked"),
        |s| s.usage[0]["kind"] = json!("task.model_selected"),
    ];
    for (n, corrupt) in cases.iter().enumerate() {
        let daemon = open(&daemon.data);
        corrupt(daemon.state.lock().unwrap().sessions.get_mut(ID).unwrap());
        assert!(check(&daemon, &params).is_err(), "case {n}");
    }
    let (reply, _answer) = channel();
    daemon.state.lock().unwrap().cards.insert(
        "card".into(),
        PendingApproval {
            card: json!({"taskId":ID}),
            reply: Reply::Mcp(reply),
            deadline: Instant::now(),
            detail: None,
        },
    );
    assert!(check(&daemon, &params).is_err());
    daemon.state.lock().unwrap().cards.clear();
    assert!(check(&daemon, &params).is_ok());
    daemon.ending.store(true, Ordering::Release);
    assert!(check(&daemon, &params).is_err());
}

#[test]
fn replacing_the_folder_or_provider_receipt_never_opens_a_new_conversation() {
    let (_guard, daemon, params) = closed();
    let (folder, runs) = {
        let state = daemon.state.lock().unwrap();
        let session = &state.sessions[ID];
        (session.folder.clone(), session.runs.clone())
    };
    let old = folder.with_file_name("before");
    fs::rename(&folder, &old).unwrap();
    fs::create_dir(&folder).unwrap();
    assert!(check(&daemon, &params).is_err());
    fs::remove_dir(&folder).unwrap();
    fs::rename(&old, &folder).unwrap();
    let binding = check(&daemon, &params).unwrap().unwrap();
    let path = runs.join("opencode/session");
    let read = || bound_thread("opencode", Some(&path), binding.as_ref());
    assert_eq!(read().unwrap(), "ses_Target");
    fs::write(&path, "ses_Other").unwrap();
    assert_eq!(read().unwrap_err(), UNVERIFIED_THREAD);
    for bad in ["", "ses_", "other", "ses_bad/id", &"x".repeat(256)] {
        fs::write(&path, bad).unwrap();
        assert_eq!(check(&daemon, &params).unwrap_err(), UNVERIFIED_THREAD);
    }
    fs::rename(&path, runs.join("old")).unwrap();
    assert_eq!(check(&daemon, &params).unwrap_err(), UNVERIFIED_THREAD);
    std::os::unix::fs::symlink(runs.join("old"), &path).unwrap();
    assert_eq!(read().unwrap_err(), UNVERIFIED_THREAD);
    assert_eq!(check(&daemon, &params).unwrap_err(), UNVERIFIED_THREAD);
}

#[test]
fn a_guarded_resume_receipt_survives_restart_without_a_second_turn() {
    let (_guard, daemon, mut params) = closed();
    let asked = admission::Asked::read(RESUME_AFTER_TURN, &params)
        .unwrap()
        .unwrap();
    let path = {
        let mut state = daemon.state.lock().unwrap();
        let s = state.sessions.get_mut(ID).unwrap();
        let mut event = json!({
            "taskId": ID, "seq":7, "turn":2, "kind":"turn.started", "tsMs":1300,
            "payload":{"repo":s.folder, "consigne":"next"}
        });
        asked.keep(&mut event["payload"]);
        s.turn_events.push(event);
        s.entries.push(message("user", 2, "next"));
        s.turns = 2;
        s.save(ID).unwrap();
        s.runs.join("session.json")
    };
    let data = daemon.data.clone();
    drop(daemon);
    let before = fs::read(&path).unwrap();
    let daemon = open(&data);
    assert_eq!(
        request(&daemon, RESUME_AFTER_TURN, &params),
        Ok(json!({"taskId":ID}))
    );
    params["expectedLastSeq"] = json!(5);
    assert_eq!(
        request(&daemon, RESUME_AFTER_TURN, &params),
        Err(admission::USED.into())
    );
    assert_eq!(fs::read(path).unwrap(), before);
    params["expectedLastSeq"] = json!(6);
    {
        let mut state = daemon.state.lock().unwrap();
        let s = state.sessions.get_mut(ID).unwrap();
        let started = s.turn_events.last().unwrap().clone();
        s.turn_events.push(started);
    }
    assert!(request(&daemon, RESUME_AFTER_TURN, &params).is_err());
}

#[test]
fn a_protected_claude_generation_requires_its_exact_revision() {
    let (_guard, daemon, mut params) = closed();
    params["engine"] = json!("claude");
    let path = daemon.state.lock().unwrap().sessions[ID]
        .runs
        .join("session.json");
    let mut record: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["engine"] = json!(ENGINE);
    record["turnEvents"][0]["payload"]["conversationHistoryRevision"] = json!(0);
    record["conversationHistory"] = json!({
        "version":1,"policy":crate::claude::HISTORY_POLICY,"enabled":true,
        "revision":0,"pending":false,"blocked":false,"redo":[]
    });
    fs::write(&path, record.to_string()).unwrap();
    let daemon = open(&daemon.data);
    let view = daemon.state.lock().unwrap().sessions[ID].view(ID);
    assert_eq!(view["instance"], ENGINE);
    assert_eq!(view["account"], CLI_LOGIN);
    assert_eq!(view["conversationHistoryRevision"], 0);
    assert!(check(&daemon, &params).is_err());
    params["expectedConversationRevision"] = json!(0);
    assert_eq!(check(&daemon, &params), Ok(None));
    params["expectedConversationRevision"] = json!(1);
    assert!(check(&daemon, &params).is_err());

    record["conversationHistory"]["version"] = json!(4);
    record["conversationHistory"]["attachmentTurns"] = json!([]);
    record["conversationHistory"]["revision"] = json!(1);
    record["conversationHistory"]["freshTurn"] = json!(2);
    record["nativeId"] = json!("00000000-0000-0000-0000-000000000022");
    record["turns"] = json!(2);
    let (repo, native) = (record["folder"].clone(), record["nativeId"].clone());
    record["turnEvents"].as_array_mut().unwrap().extend([
        json!({"taskId":ID, "seq":7, "turn":2, "kind":"turn.started", "tsMs":1300,
            "payload":{"consigne":"different", "repo":repo, "freshContext":true,
                "nativeId":native, "conversationHistoryRevision":1,
                "idempotencyKeyDigest":"fresh", "requestDigest":"new"}}),
        json!({"taskId":ID, "seq":8, "turn":2, "kind":"turn.finished", "tsMs":1400,
            "payload":{"startedSeq":7}}),
    ]);
    record["entries"]
        .as_array_mut()
        .unwrap()
        .push(message("user", 2, "different"));
    fs::write(path, record.to_string()).unwrap();
    let daemon = open(&daemon.data);
    params["expectedTurn"] = json!(2);
    params["expectedStartedSeq"] = json!(7);
    params["expectedLastSeq"] = json!(8);
    assert_eq!(check(&daemon, &params), Ok(None));
    params["expectedConversationRevision"] = json!(0);
    assert!(check(&daemon, &params).is_err());
}

#[test]
fn a_reopened_third_turn_matches_the_open_code_conversation_it_used() {
    let (_guard, daemon, mut params) = closed();
    let runs = {
        let mut state = daemon.state.lock().unwrap();
        let s = state.sessions.get_mut(ID).unwrap();
        s.turns = 3;
        s.entries.extend([
            message("user", 2, "second"),
            message("assistant", 2, "reply"),
            message("user", 3, "third"),
            interrupted(3),
        ]);
        s.turn_events.extend([
            json!({"taskId":ID, "seq":31, "turn":2, "kind":"turn.started",
                "payload":{"repo":s.folder, "consigne":"second"}}),
            json!({"taskId":ID, "seq":34, "turn":2, "kind":"turn.finished",
                "payload":{"startedSeq":31}}),
            json!({"taskId":ID, "seq":49, "turn":3, "kind":"turn.started",
                "payload":{"repo":s.folder, "consigne":"third"}}),
            json!({"taskId":ID, "seq":51, "turn":3, "kind":"turn.interrupted",
                "payload":{"startedSeq":49}}),
        ]);
        s.usage.push(json!({"taskId":ID, "seq":50, "turn":3, "kind":"tool.requested","payload":{"name":"bash"}}));
        s.save(ID).unwrap();
        s.runs.clone()
    };
    let daemon = open(&daemon.data);
    params["expectedTurn"] = json!(3);
    params["expectedStartedSeq"] = json!(49);
    params["expectedLastSeq"] = json!(51);
    let rows = journal(
        &daemon.state.lock().unwrap(),
        &json!({"taskId":ID,"limit":3}),
    )
    .unwrap();
    assert_eq!(
        rows.iter()
            .map(|row| row["seq"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [51, 50, 49]
    );
    let file = runs.join("3.jsonl");
    write_test_journal(
        &file,
        &[
            json!({"role":"input","text":"third"}),
            json!({"role":"sent"}),
            json!({"role":"start","backend":"opencode","new_session":false,"session":"ses_Target"}),
        ],
    );
    assert!(check(&daemon, &params).is_ok());
    fs::write(runs.join("opencode/session"), "ses_Different").unwrap();
    assert_eq!(check(&daemon, &params).unwrap_err(), UNVERIFIED_THREAD);
    write_test_journal(
        &file,
        &[json!({"role":"start","backend":"opencode","new_session":true,"session":null})],
    );
    assert!(check(&daemon, &params).is_err());
}

#[test]
fn codex_requires_the_bound_thread_file_of_the_same_session() {
    let (_guard, daemon, mut params) = closed();
    params["engine"] = json!("codex");
    let path = {
        let mut state = daemon.state.lock().unwrap();
        let s = state.sessions.get_mut(ID).unwrap();
        s.engine = "codex".into();
        s.runs.join(format!("codex-{}.thread", s.native_id))
    };
    assert_eq!(check(&daemon, &params).unwrap_err(), UNVERIFIED_THREAD);
    fs::write(&path, "0193ffc5-62c0-7043-80df-51270767edbb").unwrap();
    let proof = check(&daemon, &params).unwrap().unwrap();
    let read = || bound_thread("codex", Some(&path), proof.as_ref());
    assert_eq!(read().unwrap(), "0193ffc5-62c0-7043-80df-51270767edbb");
    fs::write(&path, "0193ffc5-62c0-7043-80df-51270767edbc").unwrap();
    assert_eq!(read().unwrap_err(), UNVERIFIED_THREAD);
}
