//! Same visible thread, a genuinely new Claude session without a quoted prefix.
use super::*;

const FRESH: &str = "harness_send_fresh";

fn request(daemon: &mut Daemon) -> Value {
    let rows = daemon.call(
        "harness_journal",
        json!({"taskId":"t","kind":"task.created"}),
    );
    let created = &rows[0];
    json!({
        "taskId":"t", "consigne":"Start with POMME.", "permissionMode":"plan", "attended":true,
        "engine":"claude-bash", "account":"cli", "idempotencyKey":"fresh-pomme",
        "expectedCreated":created["seq"], "expectedCreatedMs":created["tsMs"],
        "expectedTurn":2, "expectedConversationRevision":0
    })
}

#[test]
fn dev_ins_231_announces_fresh_context_on_the_session_host() {
    let trial = Trial::new(json!({}));
    let mut daemon = trial.start();
    assert_eq!(
        daemon.call("harness_status", Value::Null)["freshContextProtocol"],
        1
    );
}

#[test]
fn dev_ins_231_stale_or_ambiguous_request_never_enters_a_turn() {
    let (trial, mut daemon) = trial();
    let original = record(&trial);
    let call = request(&mut daemon);
    for (field, invalid) in [
        ("expectedTurn", json!(1)),
        ("expectedTurn", json!(0)),
        ("expectedCreated", json!(0)),
        ("expectedCreatedMs", json!(1)),
        ("expectedConversationRevision", json!(1)),
        ("engine", json!("codex")),
        ("account", json!("another")),
        ("accountHome", json!(trial.0.join("home"))),
        ("consigne", json!(" \n ")),
        ("consigne", json!("/clear")),
        (
            "attachments",
            json!([{"name":"new.txt","content":"data:text/plain;base64,QQ=="}]),
        ),
        ("origin", json!("mcp")),
        ("unattended", json!(true)),
        ("attended", json!(false)),
        ("workers", json!(true)),
        ("codeMode", json!(true)),
    ] {
        let mut bad = call.clone();
        bad[field] = invalid;
        assert!(daemon.reply(FRESH, bad)["error"].is_string(), "{field}");
    }
    for field in [
        "engine",
        "expectedConversationRevision",
        "idempotencyKey",
        "expectedCreated",
        "expectedCreatedMs",
        "expectedTurn",
        "attended",
    ] {
        let mut bad = call.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(daemon.reply(FRESH, bad)["error"].is_string(), "{field}");
    }
    assert_eq!(record(&trial), original);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
    assert_eq!(daemon.call(FRESH, call)["conversationHistoryRevision"], 1);
    idle(&mut daemon);
}

#[test]
fn dev_ins_231_undo_stops_at_the_boundary_and_redo_never_requotes_the_earlier_turns() {
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    daemon.call(FRESH, call.clone());
    idle(&mut daemon);
    let mut stale = send("Continue.");
    stale["expectedConversationRevision"] = json!(0);
    assert!(daemon.reply("harness_send", stale)["error"].is_string());
    assert_eq!(
        daemon.call(UNDO, edit(3, 1, "undo"))["turns"],
        json!([1, 2])
    );
    let mut daemon = restart(&trial, daemon, 2);
    assert!(daemon.call(HISTORY, task())["undo"].is_null());
    assert_eq!(
        daemon.call(UNDO, edit(2, 2, "forbidden"))["status"],
        "refused"
    );
    let mut fresh = call.clone();
    fresh["idempotencyKey"] = json!("fresh-after-undo");
    fresh["expectedConversationRevision"] = json!(2);
    assert!(daemon.reply(FRESH, fresh)["error"].is_string());
    assert_eq!(
        daemon.call(REDO, edit(3, 2, "redo"))["turns"],
        json!([1, 2, 3])
    );
    let mut daemon = restart(&trial, daemon, 3);
    assert_eq!(daemon.call(FRESH, call)["conversationHistoryRevision"], 1);
    let mut next = send("Which words?");
    next["expectedConversationRevision"] = json!(3);
    daemon.call("harness_resume", next);
    idle(&mut daemon);
    let log = rows(&trial, "log.jsonl");
    let prompt = log.iter().rev().find_map(|r| r["prompt"].as_str()).unwrap();
    assert!(prompt.contains("POMME") && prompt.contains("Next reply."));
    assert!(!prompt.contains("CERISE") && !prompt.contains("MANGUE"));
}

#[test]
fn dev_ins_231_starts_once_without_the_old_context_and_resumes_only_the_new_id() {
    let (trial, mut daemon) = trial();
    let before = daemon.call("harness_transcript", task());
    let mut daemon = restart(&trial, daemon, 0);
    let call = request(&mut daemon);
    let accepted = daemon.call(FRESH, call.clone());
    assert_eq!(
        accepted,
        json!({"taskId":"t","conversationHistoryRevision":1})
    );
    idle(&mut daemon);
    let mut daemon = restart(&trial, daemon, 1);
    assert_eq!(daemon.call(FRESH, call.clone()), accepted);
    assert!(daemon.reply("harness_send", call.clone())["error"].is_string());
    let mut other = call.clone();
    other["consigne"] = json!("Another message.");
    assert!(daemon.reply(FRESH, other)["error"].is_string());
    assert_eq!(daemon.call(HISTORY, task())["turns"], json!([1, 2, 3]));
    let after = daemon.call("harness_transcript", task());
    assert!(
        after
            .as_array()
            .unwrap()
            .starts_with(before.as_array().unwrap())
    );
    assert_eq!(record(&trial)["turns"], 3);
    let started = daemon.call(
        "harness_journal",
        json!({"taskId":"t","kind":"turn.started"}),
    );
    assert_eq!(started[0]["payload"]["freshContext"], true);
    assert_eq!(started[0]["payload"]["conversationHistoryRevision"], 1);
    fs::write(
        trial.0.join("script.json"),
        json!({"steps2":[{"text":"Last reply."}]}).to_string(),
    )
    .unwrap();
    let mut next = send("Continue.");
    next["expectedConversationRevision"] = json!(1);
    daemon.call("harness_resume", next);
    idle(&mut daemon);
    let seen = rows(&trial, "seen.jsonl");
    assert_eq!(seen.len(), 4);
    let id = |i: usize, flag: &str| {
        let args = seen[i]["args"].as_array().unwrap();
        args[args.iter().position(|a| a == flag).unwrap() + 1].clone()
    };
    assert_ne!(id(0, "--session-id"), id(2, "--session-id"));
    assert_eq!(id(2, "--session-id"), id(3, "--resume"));
    let log = rows(&trial, "log.jsonl");
    let prompts: Vec<_> = log
        .iter()
        .filter_map(|row| row["prompt"].as_str())
        .collect();
    assert_eq!(prompts.len(), 4);
    assert!(prompts[2].ends_with("Start with POMME."));
    assert!(!prompts[2].contains("history"));
    assert_eq!(prompts[3], "Continue.");
    for row in &log {
        assert!(row.get("title_prompt").is_none());
        assert!(
            !row["system"]
                .as_str()
                .is_some_and(|s| s.contains("CERISE") || s.contains("MANGUE"))
        );
    }
    for word in [
        "CERISE",
        "MANGUE",
        "First reply.",
        "Second reply.",
        "NEVER_REPLAY_TOOL_OUTPUT",
    ] {
        assert!(!prompts[2].contains(word));
    }
    let current = record(&trial);
    let charges: Vec<_> = current["usage"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "budget.usage")
        .collect();
    assert_eq!(charges.len(), 4);
    assert_eq!(charges[3]["payload"]["usd"], 0.02);
    assert_eq!(
        fs::read(trial.project().join("fruit.txt")).unwrap(),
        b"MANGUE\n"
    );
}

#[test]
fn dev_ins_231_two_boundaries_survive_account_handoffs_and_a_restart() {
    let (trial, mut daemon) = trial();
    let mut call = request(&mut daemon);
    daemon.call(FRESH, call.clone());
    idle(&mut daemon);
    call["expectedTurn"] = json!(3);
    call["expectedConversationRevision"] = json!(1);
    call["idempotencyKey"] = json!("fresh-raisin");
    call["consigne"] = json!("Remember RAISIN.");
    call["attachments"] = json!([]);
    assert_eq!(daemon.call(FRESH, call)["conversationHistoryRevision"], 2);
    idle(&mut daemon);
    let mut daemon = restart(&trial, daemon, 2);
    let other = trial.0.join("other");
    fs::create_dir(&other).unwrap();
    let mut switched = send("Continue elsewhere.");
    switched["expectedConversationRevision"] = json!(2);
    switched["account"] = json!("other");
    switched["accountHome"] = json!(other);
    daemon.call("harness_resume", switched);
    idle(&mut daemon);
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(12)).success());
    // A switch disabled future edits. A damaged persisted handoff still must
    // not cross the latest boundary on an ordinary resume.
    let path = run_folder(&trial).join("session.json");
    let saved = record(&trial);
    let mut damaged = saved.clone();
    damaged["handoff"] = json!("An earlier conversation.");
    fs::write(&path, damaged.to_string()).unwrap();
    let mut blocked = trial.start();
    assert!(blocked.reply("harness_resume", send("Wait."))["error"].is_string());
    assert_eq!(rows(&trial, "seen.jsonl").len(), 5);
    blocked.close();
    assert!(blocked.exit(Duration::from_secs(12)).success());
    fs::write(&path, saved.to_string()).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let mut again = send("Come back.");
    again["account"] = json!("cli");
    daemon.call("harness_resume", again);
    idle(&mut daemon);
    let log = rows(&trial, "log.jsonl");
    let systems: Vec<_> = log
        .iter()
        .filter_map(|row| row["system"].as_str())
        .collect();
    assert_eq!(systems.len(), 6);
    for system in &systems[4..] {
        assert!(system.contains("RAISIN"));
        for word in [
            "CERISE",
            "MANGUE",
            "POMME",
            "First reply.",
            "Second reply.",
            "NEVER_REPLAY_TOOL_OUTPUT",
        ] {
            assert!(!system.contains(word));
        }
    }
    assert_eq!(
        daemon.call(HISTORY, task())["turns"],
        json!([1, 2, 3, 4, 5, 6])
    );
}

#[test]
fn dev_ins_231_fork_only_quotes_the_current_context() {
    use sha2::{Digest, Sha256};
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    daemon.call(FRESH, call);
    idle(&mut daemon);
    let folder = daemon.call(
        "harness_session_folder",
        json!({"taskId":"t","verified":true}),
    );
    let mut fork = json!({
        "taskId":"t","forkId":"fork","anchorTurn":1,"expectedTurn":3,
        "expectedRevision":1,"files":"shared","idempotencyKey":"fork-after-fresh",
        "expectedCreated":folder["created"],"expectedCreatedMs":folder["createdMs"],
        "expectedFolderIdentity":folder["identity"],
        "responseDigest":format!("{:x}", Sha256::digest("First reply.".as_bytes()))
    });
    assert_eq!(
        daemon.call("harness_fork_conversation", fork.clone())["status"],
        "refused"
    );
    fork["anchorTurn"] = json!(3);
    fork["responseDigest"] = json!(format!("{:x}", Sha256::digest("Next reply.".as_bytes())));
    assert_eq!(
        daemon.call("harness_fork_conversation", fork)["status"],
        "done"
    );
    let child = fs::read_dir(trial.data())
        .unwrap()
        .flatten()
        .find_map(|dir| {
            let value: Value =
                serde_json::from_slice(&fs::read(dir.path().join("session.json")).ok()?).ok()?;
            (value["taskId"] == "fork").then_some(value)
        })
        .unwrap();
    let quote = child["conversationHistory"]["origin"]["quoted"]
        .as_str()
        .unwrap();
    assert!(quote.contains("POMME") && quote.contains("Next reply."));
    assert!(!quote.contains("CERISE") && !quote.contains("MANGUE"));
}

#[test]
fn dev_ins_231_missing_or_damaged_boundary_preserves_the_transcript_but_blocks_restart() {
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    daemon.call(FRESH, call.clone());
    idle(&mut daemon);
    let transcript = daemon.call("harness_transcript", task());
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(12)).success());
    let file = run_folder(&trial).join("session.json");
    let saved = record(&trial);
    assert_eq!(saved["conversationHistory"]["version"], 4);
    for change in [
        "missing",
        "downgrade",
        "wrong_turn",
        "wrong_native",
        "missing_marker",
    ] {
        let mut bad = saved.clone();
        match change {
            "missing" => bad["conversationHistory"] = Value::Null,
            "downgrade" => bad["conversationHistory"]["version"] = json!(1),
            "wrong_turn" => bad["conversationHistory"]["freshTurn"] = json!(1),
            "wrong_native" => {
                bad["nativeId"] = json!(run_folder(&trial).file_name().unwrap().to_str().unwrap())
            }
            _ => {
                let start = bad["turnEvents"]
                    .as_array_mut()
                    .unwrap()
                    .iter_mut()
                    .find(|row| row["kind"] == "turn.started" && row["turn"] == 3)
                    .unwrap();
                start["payload"]
                    .as_object_mut()
                    .unwrap()
                    .remove("freshContext");
            }
        }
        fs::write(&file, bad.to_string()).unwrap();
        let mut daemon = trial.start();
        assert_eq!(daemon.call("harness_transcript", task()), transcript);
        assert_eq!(daemon.call(HISTORY, task())["files"], json!([]));
        let mut next = send("Not again.");
        next["expectedConversationRevision"] = json!(1);
        assert!(
            daemon.reply("harness_resume", next)["error"].is_string(),
            "{change}"
        );
        assert!(
            daemon.reply("harness_resume", send("Old client."))["error"].is_string(),
            "{change}"
        );
        assert_eq!(rows(&trial, "seen.jsonl").len(), 3);
        daemon.close();
        assert!(daemon.exit(Duration::from_secs(12)).success());
    }
}

#[test]
fn dev_ins_231_no_proof_or_an_unfinished_copy_does_not_consume_the_key() {
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    let dir = run_folder(&trial);
    let held = dir.join("copies/held");
    fs::create_dir(&held).unwrap();
    let before = record(&trial);
    assert!(daemon.reply(FRESH, call.clone())["error"].is_string());
    assert!(held.exists());
    assert_eq!(record(&trial), before);
    fs::remove_dir(&held).unwrap();
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(12)).success());
    for field in ["conversationHistory", "folderIdentity"] {
        let mut bad = before.clone();
        bad.as_object_mut().unwrap().remove(field);
        fs::write(dir.join("session.json"), bad.to_string()).unwrap();
        let mut daemon = trial.start();
        assert!(daemon.reply(FRESH, call.clone())["error"].is_string());
        assert_eq!(record(&trial), bad);
        daemon.close();
        assert!(daemon.exit(Duration::from_secs(12)).success());
    }
    fs::write(dir.join("session.json"), before.to_string()).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call(FRESH, call);
    idle(&mut daemon);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 3);
}

#[test]
fn dev_ins_231_an_unconfirmed_launch_cannot_resume_or_spend_the_message_twice() {
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    fs::write(
        trial.0.join("script.json"),
        json!({"no_init":true,"steps":[{"text":"No identity."}]}).to_string(),
    )
    .unwrap();
    let admitted = daemon.call(FRESH, call.clone());
    let (done, _) = daemon.finish_turn("t");
    assert!(done["error"].is_string());
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(12)).success());
    let mut daemon = trial.start();
    let snapshot = daemon.call("subscribe", Value::Null);
    assert!(snapshot["tasks"][0]["conversationHistoryRevision"].is_null());
    assert_eq!(daemon.call(FRESH, call), admitted);
    let mut next = send("Continue.");
    next["expectedConversationRevision"] = json!(1);
    assert!(daemon.reply("harness_resume", next)["error"].is_string());
    assert_eq!(record(&trial)["resumable"], false);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 3);
}

#[test]
fn dev_ins_231_confirmed_account_is_preserved_and_never_chosen_by_a_path() {
    let trial = Trial::new(json!({"steps":[{"text":"Start."}],"steps_next":[{"text":"Fresh."}]}));
    let other = trial.0.join("other");
    fs::create_dir(&other).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call("harness_start",json!({
        "taskId":"t","repo":trial.project(),"engine":"claude-bash",
        "permissionMode":"plan","consigne":"Remember CERISE.","account":"other","accountHome":other
    }));
    idle(&mut daemon);
    let mut call = request(&mut daemon);
    call["expectedTurn"] = json!(1);
    assert!(daemon.reply(FRESH, call.clone())["error"].is_string());
    call["account"] = json!("other");
    call["accountHome"] = json!(trial.0.join("home"));
    assert!(daemon.reply(FRESH, call.clone())["error"].is_string());
    call.as_object_mut().unwrap().remove("accountHome");
    daemon.call(FRESH, call);
    idle(&mut daemon);
    let seen = rows(&trial, "seen.jsonl");
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[1]["config_dir"], json!(other));
}

#[test]
fn dev_ins_231_failed_admission_then_retry_and_concurrent_message() {
    let (trial, mut daemon) = trial();
    let call = request(&mut daemon);
    let prior = record(&trial);
    let path = run_folder(&trial).join("session.json");
    let held = path.with_extension("prior");
    fs::rename(&path, &held).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(daemon.reply(FRESH, call.clone())["error"].is_string());
    fs::remove_dir(&path).unwrap();
    fs::rename(&held, &path).unwrap();
    assert_eq!(record(&trial), prior);
    let history = daemon.call(HISTORY, task());
    assert_eq!(history["revision"], 0);
    assert_eq!(history["turns"], json!([1, 2]));
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
    fs::write(
        trial.0.join("script.json"),
        json!({"steps":[{"wait_steer":true},{"text":"One answer."}]}).to_string(),
    )
    .unwrap();
    let ack = daemon.call(FRESH, call.clone());
    let until = Instant::now() + Duration::from_secs(8);
    while !fs::read_to_string(trial.0.join("log.jsonl"))
        .unwrap()
        .contains("Start with POMME.")
    {
        assert!(Instant::now() < until);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(daemon.call(FRESH, call.clone()), ack);
    let mut competing = call;
    competing["idempotencyKey"] = json!("racing");
    competing["expectedTurn"] = json!(3);
    competing["expectedConversationRevision"] = json!(1);
    assert!(daemon.reply(FRESH, competing)["error"].is_string());
    let stale = daemon.call(
        "harness_steer",
        json!({"taskId":"t","expectedTurn":2,"text":"Too late."}),
    );
    assert_eq!(stale["status"], "unavailable");
    let guide = daemon.call(
        "harness_steer",
        json!({"taskId":"t","expectedTurn":3,"text":"New direction."}),
    );
    assert_eq!(guide["status"], "steered");
    idle(&mut daemon);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 3);
    let transcript = daemon.call("harness_transcript", task()).to_string();
    assert!(transcript.contains("New direction.") && !transcript.contains("Too late."));
}
