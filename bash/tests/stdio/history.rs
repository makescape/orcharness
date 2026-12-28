//! The actual stdio daemon and sandbox. The existing scripted Claude records what the adapter
//! sends on the wire, so the assertions do not depend on a model following a particular prompt.
use super::*;
#[path = "history_attachments.rs"]
mod attachments;
#[path = "history_fork.rs"]
mod fork;
#[path = "history_fresh.rs"]
mod fresh;
use orcharness_rpc::methods::{
    CONVERSATION_HISTORY as HISTORY, REDO_CONVERSATION_TURN as REDO, UNDO_CONVERSATION_TURN as UNDO,
};

fn task() -> Value {
    json!({"taskId":"t"})
}

fn edit(turn: u32, revision: u32, key: &str) -> Value {
    json!({"taskId":"t","expectedTurn":turn,"expectedRevision":revision,
        "files":"keep","idempotencyKey":key})
}

fn send(text: &str) -> Value {
    json!({"taskId":"t","consigne":text,"permissionMode":"full","idempotencyKey":text})
}

fn idle(daemon: &mut Daemon) {
    let (idle, _) = daemon.finish_turn("t");
    assert!(idle["error"].is_null(), "{idle}");
}

fn trial() -> (Trial, Daemon) {
    let trial = Trial::new(json!({
        "steps":[{"command":"echo NEVER_REPLAY_TOOL_OUTPUT"},{"text":"First reply."}],
        "steps2":[{"command":"echo MANGUE > fruit.txt"},{"text":"Second reply."}],
        "steps_next":[{"text":"Next reply."}]
    }));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let params = json!({"taskId":"t","repo":trial.project(),"placement":"folder",
        "engine":"claude-bash","permissionMode":"full","consigne":"Remember CERISE."});
    let started = daemon.call("harness_start", params);
    assert_eq!(started["conversationHistoryRevision"], 0);
    idle(&mut daemon);
    let accepted = daemon.call("harness_send", send("Remember MANGUE."));
    assert_eq!(accepted["conversationHistoryRevision"], 0);
    idle(&mut daemon);
    (trial, daemon)
}

fn restart(trial: &Trial, mut daemon: Daemon, revision: u32) -> Daemon {
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(12)).success());
    let mut daemon = trial.start();
    let tasks = daemon.call("subscribe", Value::Null);
    assert_eq!(tasks["tasks"][0]["state"], "closed");
    assert_eq!(tasks["tasks"][0]["conversationHistoryRevision"], revision);
    daemon
}

fn rows(trial: &Trial, name: &str) -> Vec<Value> {
    fs::read_to_string(trial.0.join(name))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn run_folder(trial: &Trial) -> PathBuf {
    fs::read_dir(trial.data())
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.join("session.json").exists())
        .unwrap()
}

fn record(trial: &Trial) -> Value {
    serde_json::from_slice(&fs::read(run_folder(trial).join("session.json")).unwrap()).unwrap()
}

#[test]
fn conversation_history_only_announces_the_engine_with_a_verified_fresh_start() {
    let trial = Trial::new(json!({}));
    let mut daemon = trial.start();
    let status = daemon.call("harness_status", Value::Null);
    assert_eq!(status["conversationHistoryProtocol"], 1);
    assert_eq!(
        status["conversationHistoryEngines"],
        json!([{"engine":"claude-bash","conversation":"recap"}])
    );
    assert!(status["turnHistoryProtocol"].is_null());
    assert!(status["variantForkProtocol"].is_null());
    for name in [HISTORY, UNDO, REDO] {
        let request = if name == HISTORY {
            task()
        } else {
            edit(1, 0, "absent")
        };
        assert_eq!(daemon.reply(name, request)["error"], "Unknown Bash session");
    }
}

#[test]
fn conversation_edits_are_exclusive_and_keep_their_receipts_across_restarts() {
    let (trial, mut daemon) = trial();
    let transcript = daemon.call("harness_transcript", task());
    let original = record(&trial);
    let before = daemon.call(HISTORY, json!({"taskId":"t","preview":true}));
    assert_eq!(before["turns"], json!([1, 2]));
    assert_eq!(before["files"], json!(["keep"]));
    assert_eq!(
        before["undo"],
        json!({"turn":2,"prompt":"Remember MANGUE."})
    );
    assert!(before["redo"].is_null());
    let stale = daemon.call(UNDO, edit(1, 0, "one"));
    assert_eq!(stale["code"], "top_changed");
    assert_eq!(stale["top"], 2);
    let mut restore = edit(2, 0, "one");
    restore["files"] = json!("restore");
    assert!(daemon.reply(UNDO, restore)["error"].is_string());
    assert_eq!(record(&trial), original);

    let undo = edit(2, 0, "one");
    let done = daemon.call(UNDO, undo.clone());
    assert_eq!(done["status"], "done");
    assert_eq!(done["files"], "kept");
    assert_eq!(done["changedFiles"], json!([]));
    assert_eq!(done["turns"], json!([1]));
    assert_eq!(done["conversation"], "recap");
    assert_eq!(done["revision"], 1);
    assert!(done.get("backup").is_none());
    let event = daemon.event();
    assert_eq!(event["type"], "transcriptChanged");
    assert_eq!(event["seq"], done["seq"]);
    assert_eq!(event["reverted"], true);
    assert_eq!(event["conversationHistoryRevision"], 1);
    assert_eq!(daemon.call(UNDO, undo.clone()), done);
    assert!(daemon.reply(REDO, undo.clone())["error"].is_string());
    let hidden = record(&trial);
    let old = daemon.call("harness_send", send("Remember MANGUE."));
    assert_eq!(old, json!({"taskId":"t","conversationHistoryRevision":0}));
    assert_ne!(hidden["nativeId"], original["nativeId"]);
    assert_eq!(hidden["resumable"], false);
    assert!(hidden["handoff"].is_null());
    assert!(!hidden["entries"].to_string().contains("MANGUE"));
    assert_eq!(hidden["turns"], 2);
    assert_eq!(hidden["usage"], original["usage"]);

    let mut daemon = restart(&trial, daemon, 1);
    let lookup = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"one"}));
    assert_eq!(lookup["receipt"], done);
    assert_eq!(lookup["redo"], before["undo"]);
    let redone = daemon.call(REDO, edit(2, 1, "two"));
    assert_eq!(redone["turns"], json!([1, 2]));
    assert_eq!(redone["revision"], 2);
    assert_ne!(record(&trial)["nativeId"], hidden["nativeId"]);
    let mut daemon = restart(&trial, daemon, 2);
    assert_eq!(daemon.call(UNDO, undo), done);
    assert_eq!(daemon.call(UNDO, edit(2, 0, "aba"))["code"], "top_changed");
    assert_eq!(daemon.call("harness_transcript", task()), transcript);
    assert_eq!(
        fs::read(trial.project().join("fruit.txt")).unwrap(),
        b"MANGUE\n"
    );
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2, "edits spent a turn");
}

#[test]
fn conversation_after_undo_starts_fresh_once_and_a_new_admission_expires_redo() {
    let (trial, mut daemon) = trial();
    daemon.call(UNDO, edit(2, 0, "forget"));
    let mut daemon = restart(&trial, daemon, 1);
    let mut next = send("Which words?");
    assert_eq!(
        daemon.reply("harness_resume", next.clone())["error"],
        "Bash conversation changed. Reload the session before sending."
    );
    next["expectedConversationRevision"] = json!(0);
    assert!(daemon.reply("harness_resume", next.clone())["error"].is_string());
    assert_eq!(daemon.call(HISTORY, task())["redo"]["turn"], 2);
    let mut wrong = next.clone();
    wrong["expectedConversationRevision"] = json!(1);
    wrong["engine"] = json!("codex");
    assert!(daemon.reply("harness_resume", wrong)["error"].is_string());
    // An old, already admitted request is acknowledged without running its hidden turn again.
    daemon.call("harness_send", send("Remember MANGUE."));
    assert_eq!(daemon.call(HISTORY, task())["redo"]["turn"], 2);
    next["expectedConversationRevision"] = json!(1);
    let accepted = daemon.call("harness_resume", next.clone());
    assert_eq!(accepted["conversationHistoryRevision"], 1);
    idle(&mut daemon);
    let mut daemon = restart(&trial, daemon, 1);
    daemon.call("harness_resume", next);
    let view = daemon.call(HISTORY, task());
    assert_eq!(view["turns"], json!([1, 3]));
    assert!(view["redo"].is_null());
    assert_eq!(
        daemon.call(REDO, edit(2, 1, "expired"))["code"],
        "redo_expired"
    );
    // The fourth process is another --resume. Give it its own script so it does not
    // deliberately repeat the second turn's file-writing command.
    fs::write(
        trial.0.join("script.json"),
        json!({"steps2":[{"text":"Last reply."}]}).to_string(),
    )
    .unwrap();
    daemon.call("harness_resume", send("A final question."));
    idle(&mut daemon);
    let seen = rows(&trial, "seen.jsonl");
    assert_eq!(seen.len(), 4);
    // The scripted provider reports a cumulative 0.01 for each native session. Only
    // the two fresh generations charge, irrespective of how many edits were applied.
    let current = record(&trial);
    let charges: Vec<_> = current["usage"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "budget.usage")
        .collect();
    assert_eq!(charges.len(), 4);
    assert_eq!(charges[0]["payload"]["added"]["usd"], 0.01);
    assert_eq!(charges[1]["payload"]["added"]["usd"], 0.0);
    assert_eq!(charges[2]["payload"]["added"]["usd"], 0.01);
    assert_eq!(charges[3]["payload"]["added"]["usd"], 0.0);
    assert_eq!(charges[3]["payload"]["usd"], 0.02);
    let id = |i: usize, flag: &str| {
        let args = seen[i]["args"].as_array().unwrap();
        args[args.iter().position(|a| a == flag).unwrap() + 1].clone()
    };
    assert_eq!(id(0, "--session-id"), id(1, "--resume"));
    assert_ne!(id(0, "--session-id"), id(2, "--session-id"));
    assert_eq!(id(2, "--session-id"), id(3, "--resume"));
    let log = rows(&trial, "log.jsonl");
    let prompts: Vec<_> = log
        .iter()
        .filter_map(|row| row["prompt"].as_str())
        .collect();
    assert_eq!(prompts.len(), 4);
    assert!(prompts[2].contains("CERISE") && prompts[2].contains("First reply."));
    assert!(!prompts[2].contains("MANGUE") && !prompts[2].contains("Second reply."));
    assert!(!prompts[2].contains("NEVER_REPLAY_TOOL_OUTPUT"));
    assert!(prompts[2].ends_with("Which words?"));
    assert_eq!(prompts[3], "A final question.");
    assert!(
        log.iter()
            .filter_map(|row| row["system"].as_str())
            .all(|system| !system.contains("CERISE") && !system.contains("MANGUE"))
    );
    let transcript = daemon.call("harness_transcript", task());
    assert!(!transcript.to_string().contains("MANGUE"));
    assert_eq!(
        transcript
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["turn"] == 3)
            .unwrap()["content"][0]["text"],
        "Which words?"
    );
    assert_eq!(
        fs::read(trial.project().join("fruit.txt")).unwrap(),
        b"MANGUE\n"
    );
}

#[test]
fn conversation_undo_and_redo_move_a_guided_turn_as_a_unit() {
    let trial = Trial::new(json!({"steps":[{"wait_steer":true},{"text":"Kept reply."}],
        "steps_next":[{"text":"Fresh reply."}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_engine(
        &mut daemon,
        &trial.project(),
        "t",
        "claude-bash",
        None,
        "Initial prompt.",
    );
    let until = Instant::now() + Duration::from_secs(8);
    while !fs::read_to_string(trial.0.join("log.jsonl"))
        .unwrap_or_default()
        .contains("Initial prompt.")
    {
        assert!(
            Instant::now() < until,
            "the engine has not received the prompt"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let busy = daemon.call(UNDO, edit(1, 0, "try"));
    assert_eq!(busy["code"], "turn_running");
    assert_eq!(daemon.call(HISTORY, task())["busy"], true);
    let status = daemon.call(
        "harness_steer",
        json!({"taskId":"t","expectedTurn":1,"text":"Add ABRICOT."}),
    );
    assert_eq!(status["status"], "steered");
    idle(&mut daemon);
    let original = daemon.call("harness_transcript", task());
    assert!(original.to_string().contains("ABRICOT"));
    let undo = daemon.call(UNDO, edit(1, 0, "try"));
    assert_eq!(undo["prompt"], "Initial prompt.");
    assert_eq!(daemon.call("harness_transcript", task()), json!([]));
    let mut daemon = restart(&trial, daemon, 1);
    daemon.call(REDO, edit(1, 1, "redo"));
    assert_eq!(daemon.call("harness_transcript", task()), original);
    let mut daemon = restart(&trial, daemon, 2);
    let mut next = send("New prompt.");
    next["expectedConversationRevision"] = json!(2);
    daemon.call("harness_resume", next);
    idle(&mut daemon);
    let log = rows(&trial, "log.jsonl");
    let prompt = log
        .iter()
        .rev()
        .find_map(|row| row["prompt"].as_str())
        .unwrap();
    assert!(prompt.find("Initial prompt.").unwrap() < prompt.find("Add ABRICOT.").unwrap());
    assert!(prompt.find("Add ABRICOT.").unwrap() < prompt.find("New prompt.").unwrap());
    assert_eq!(prompt.matches("Add ABRICOT.").count(), 1);
}

#[test]
fn conversation_allows_multiple_edits_and_rejects_pending_subagent_work() {
    let (trial, mut daemon) = trial();
    let before = daemon.call("harness_transcript", task());
    let record_path = run_folder(&trial).join("copies/1.json");
    fs::write(&record_path, b"{}").unwrap();
    assert_eq!(
        daemon.call(UNDO, edit(2, 0, "first"))["code"],
        "unsupported"
    );
    assert_eq!(fs::read(&record_path).unwrap(), b"{}");
    fs::remove_file(record_path).unwrap();
    daemon.call(UNDO, edit(2, 0, "first"));
    assert_eq!(daemon.call(UNDO, edit(1, 1, "second"))["turns"], json!([]));
    let mut daemon = restart(&trial, daemon, 2);
    assert_eq!(daemon.call(REDO, edit(1, 2, "third"))["turns"], json!([1]));
    let mut daemon = restart(&trial, daemon, 3);
    assert_eq!(
        daemon.call(REDO, edit(2, 3, "fourth"))["turns"],
        json!([1, 2])
    );
    assert_eq!(daemon.call("harness_transcript", task()), before);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
}

#[test]
fn conversation_downgrade_reads_only_the_visible_entries_and_never_adopts_legacy_sessions() {
    let (trial, mut daemon) = trial();
    let before = record(&trial);
    let receipt = daemon.call(UNDO, edit(2, 0, "lost"));
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut file = record(&trial);
    assert_ne!(file["nativeId"], before["nativeId"]);
    // The old writer keeps the physical turn count and turn events, ignoring extension fields.
    file.as_object_mut().unwrap().remove("conversationHistory");
    fs::write(run_folder(&trial).join("session.json"), file.to_string()).unwrap();
    let mut daemon = trial.start();
    let snapshot = daemon.call("subscribe", Value::Null);
    assert!(
        snapshot["tasks"][0]
            .get("conversationHistoryRevision")
            .is_none()
    );
    assert!(
        !daemon
            .call("harness_transcript", task())
            .to_string()
            .contains("MANGUE")
    );
    let recovered = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"lost"}));
    assert_eq!(recovered["files"], json!([]));
    assert_eq!(recovered["receipt"], receipt);
    assert_eq!(
        daemon.call(REDO, edit(2, 1, "invalid"))["code"],
        "unsupported"
    );
    assert_eq!(record(&trial), file);
}

#[test]
fn conversation_lost_response_and_corrupt_recovery_do_not_repeat_or_reconnect() {
    let (trial, mut daemon) = trial();
    daemon.ask(UNDO, edit(2, 0, "lost"));
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut daemon = trial.start();
    let read = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"lost"}));
    assert_eq!(read["receipt"]["status"], "done");
    assert_eq!(read["receipt"]["turn"], 2);
    assert_eq!(daemon.call(UNDO, edit(2, 0, "lost")), read["receipt"]);
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut file = record(&trial);
    file["resumable"] = json!(true);
    fs::write(run_folder(&trial).join("session.json"), file.to_string()).unwrap();
    let mut daemon = trial.start();
    assert_eq!(
        daemon.call(UNDO, edit(1, 1, "blocked"))["code"],
        "engine_not_stopped"
    );
    assert!(daemon.reply("harness_resume", send("Must not start."))["error"].is_string());
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
}

#[test]
fn conversation_uses_only_explicit_rules_on_the_first_turn_and_after_an_edit() {
    let trial = Trial::new(
        json!({"title":"ok","steps":[{"text":"First reply."}],"steps_next":[{"text":"Revised."}]}),
    );
    let user_dir = trial.0.join("home/.claude");
    fs::create_dir(&user_dir).unwrap();
    fs::write(user_dir.join("CLAUDE.md"), "USER_RULE_TEST").unwrap();
    fs::write(
        trial.project().join("CLAUDE.md"),
        "PROJECT_RULE_TEST\n@AGENTS.md\n",
    )
    .unwrap();
    fs::write(trial.project().join("AGENTS.md"), "INCLUDED_RULE_TEST").unwrap();
    fs::write(trial.project().join("CLAUDE.local.md"), "LOCAL_RULE_TEST").unwrap();

    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    daemon.call(
        "harness_start",
        json!({"taskId":"t","repo":trial.project(),
        "placement":"folder","engine":"claude-bash","permissionMode":"full",
        "attended":true,"consigne":"First prompt."}),
    );
    idle(&mut daemon);
    let deadline = Instant::now() + Duration::from_secs(8);
    while daemon.call(HISTORY, task())["busy"] == true {
        assert!(Instant::now() < deadline, "title still pending");
        std::thread::sleep(Duration::from_millis(20));
    }
    let before = rows(&trial, "log.jsonl");
    let title = before
        .iter()
        .find(|row| row.get("title_prompt").is_some())
        .unwrap();
    assert_eq!(title["automatic_memory_disabled"], true);
    assert_eq!(title["native_rules_disabled"], true);
    assert_eq!(daemon.call(UNDO, edit(1, 0, "drop"))["status"], "done");
    let mut daemon = restart(&trial, daemon, 1);
    let mut next = send("A fresh prompt.");
    next["expectedConversationRevision"] = json!(1);
    daemon.call("harness_resume", next);
    idle(&mut daemon);
    let log = rows(&trial, "log.jsonl");
    let envs: Vec<_> = log.iter().filter_map(|row| row.get("env")).collect();
    assert_eq!(envs.len(), 2);
    for env in envs {
        assert_eq!(env["CLAUDE_CODE_DISABLE_AUTO_MEMORY"], "1");
        assert_eq!(env["CLAUDE_CODE_DISABLE_CLAUDE_MDS"], "1");
        assert!(env.get("ORCHARNESS_BASH_RECAP").is_none());
    }
    let prompts: Vec<_> = log
        .iter()
        .filter_map(|row| row["system"].as_str())
        .collect();
    assert_eq!(prompts.len(), 2);
    for prompt in &prompts {
        for rule in [
            "USER_RULE_TEST",
            "PROJECT_RULE_TEST",
            "INCLUDED_RULE_TEST",
            "LOCAL_RULE_TEST",
        ] {
            assert_eq!(prompt.matches(rule).count(), 1, "{rule}");
        }
        assert!(!prompt.contains("First prompt."));
    }
    assert_eq!(prompts[0], prompts[1], "the stable prefix changed");
    let messages: Vec<_> = log
        .iter()
        .filter_map(|row| row["prompt"].as_str())
        .collect();
    assert_eq!(messages.len(), 2);
    assert!(!messages[1].contains("First prompt."));
    assert!(messages[1].ends_with("A fresh prompt."));
}

#[test]
fn conversation_unprotected_generation_cannot_offer_an_edit_after_restart() {
    let (trial, mut daemon) = trial();
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut saved = record(&trial);
    saved["conversationHistory"]
        .as_object_mut()
        .unwrap()
        .remove("policy");
    fs::write(run_folder(&trial).join("session.json"), saved.to_string()).unwrap();
    let mut daemon = trial.start();
    assert!(
        daemon.call("subscribe", Value::Null)["tasks"][0]
            .get("conversationHistoryRevision")
            .is_none()
    );
    assert_eq!(daemon.call(HISTORY, task())["files"], json!([]));
    assert_ne!(daemon.call(UNDO, edit(2, 0, "no-proof"))["status"], "done");
    assert_eq!(record(&trial), saved);
}

#[test]
fn conversation_record_write_failures_restore_both_stacks_before_any_ack() {
    let (trial, mut daemon) = trial();
    let path = run_folder(&trial).join("session.json");
    let held = path.with_extension("prior");
    let prevent_commit = || {
        fs::rename(&path, &held).unwrap();
        fs::create_dir(&path).unwrap();
    };
    let recover = || {
        fs::remove_dir(&path).unwrap();
        fs::rename(&held, &path).unwrap();
    };
    let before = record(&trial);
    let key = edit(2, 0, "same");
    prevent_commit();
    assert!(daemon.reply(UNDO, key.clone())["error"].is_string());
    let view = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"same"}));
    assert_eq!(view["turns"], json!([1, 2]));
    assert_eq!(view["receipt"]["status"], "none");
    assert_eq!(view["revision"], 0);
    recover();
    assert_eq!(record(&trial), before);
    assert_eq!(daemon.call(UNDO, key)["status"], "done");
    let edited = record(&trial);
    let mut attempt = send("No admission.");
    attempt["expectedConversationRevision"] = json!(1);
    prevent_commit();
    assert!(daemon.reply("harness_send", attempt)["error"].is_string());
    recover();
    assert_eq!(record(&trial), edited);
    assert_eq!(daemon.call(HISTORY, task())["redo"]["turn"], 2);
    assert_eq!(
        daemon.call(REDO, edit(2, 1, "redo"))["turns"],
        json!([1, 2])
    );
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
}

#[test]
fn conversation_stop_is_not_a_daemon_crash_and_the_cut_turn_can_be_edited() {
    let trial = Trial::new(json!({"steps":[{"wait_interrupt":true}]}));
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_turn(&mut daemon, &trial.project(), "t");
    let path = run_folder(&trial).join("1.jsonl");
    let until = Instant::now() + Duration::from_secs(8);
    while !fs::read_to_string(&path)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .any(|row| row["role"] == "start")
    {
        assert!(Instant::now() < until, "no confirmed Claude start");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(daemon.call("harness_stop", task()), true);
    let mut daemon = restart(&trial, daemon, 0);
    let cut = daemon.call("harness_transcript", task());
    assert!(cut.to_string().contains("turn.interrupted"));
    assert_eq!(daemon.call(UNDO, edit(1, 0, "cut"))["turns"], json!([]));
    let mut daemon = restart(&trial, daemon, 1);
    daemon.call(REDO, edit(1, 1, "restore"));
    assert_eq!(daemon.call("harness_transcript", task()), cut);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 1);
}

#[test]
fn conversation_an_attachment_in_a_legacy_folder_keeps_only_prior_receipts() {
    let (trial, mut daemon) = trial();
    let done = daemon.call(UNDO, edit(2, 0, "before-file"));
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(8)).success());
    // A previous daemon could edit text but did not identify this folder.
    let mut legacy = record(&trial);
    assert_eq!(legacy["conversationHistory"]["version"], 1);
    legacy.as_object_mut().unwrap().remove("folderIdentity");
    fs::write(run_folder(&trial).join("session.json"), legacy.to_string()).unwrap();
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    let mut attach = send("Read this attachment.");
    attach["expectedConversationRevision"] = json!(1);
    attach["attachments"] = json!([{"name":"fruit.txt","content":"data:text/plain;base64,QQ=="}]);
    let response = daemon.call("harness_send", attach);
    assert!(response.get("conversationHistoryRevision").is_none());
    idle(&mut daemon);
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut daemon = trial.start();
    let view = daemon.call(
        HISTORY,
        json!({"taskId":"t","idempotencyKey":"before-file"}),
    );
    assert_eq!(view["receipt"], done);
    assert_eq!(view["files"], json!([]));
    assert_eq!(view["turns"], json!([1, 3]));
    assert!(
        daemon.reply("harness_turn_attachments", json!({"taskId":"t","turn":3}))["error"]
            .is_string()
    );
    assert_eq!(
        daemon.call(UNDO, edit(3, 1, "after-file"))["code"],
        "unsupported"
    );
    let log = rows(&trial, "log.jsonl");
    let prompt = log
        .iter()
        .rev()
        .find_map(|row| row["prompt"].as_str())
        .unwrap();
    assert!(prompt.contains("CERISE") && !prompt.contains("MANGUE"));
}

#[test]
fn conversation_changed_login_cannot_receive_a_hidden_or_visible_prefix() {
    let (trial, mut daemon) = trial();
    daemon.call(UNDO, edit(2, 0, "original"));
    let before = record(&trial);
    let home = trial.0.join("other");
    fs::create_dir(&home).unwrap();
    let mut wrong = send("Do not start.");
    wrong["account"] = json!("second");
    wrong["accountHome"] = json!(home);
    wrong["expectedConversationRevision"] = json!(1);
    assert!(daemon.reply("harness_resume", wrong)["error"].is_string());
    assert_eq!(record(&trial), before);
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let mut file = before;
    file["account"] = json!("second");
    file["accountHome"] = json!(home);
    fs::write(run_folder(&trial).join("session.json"), file.to_string()).unwrap();
    let mut daemon = trial.start();
    assert!(
        daemon.call("subscribe", Value::Null)["tasks"][0]
            .get("conversationHistoryRevision")
            .is_none()
    );
    assert!(daemon.reply("harness_resume", send("Never resend."))["error"].is_string());
    assert_eq!(record(&trial), file);
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
}

#[test]
fn conversation_recovery_rejects_a_foreign_or_reused_native_identifier() {
    let (trial, mut daemon) = trial();
    let original = record(&trial);
    let initial = original["nativeId"].clone();
    daemon.call(UNDO, edit(2, 0, "new-native"));
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(10)).success());
    let path = run_folder(&trial).join("session.json");
    let mut reused = record(&trial);
    reused["nativeId"] = initial.clone();
    let event = reused["turnEvents"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|event| event["kind"] == "conversation.edited")
        .unwrap();
    event["payload"]["nativeId"] = initial;
    let mut foreign = original;
    foreign["nativeId"] = json!("another-session");
    for invalid in [foreign, reused] {
        fs::write(&path, invalid.to_string()).unwrap();
        let mut daemon = trial.start();
        let task_state = daemon.call("subscribe", Value::Null);
        assert!(
            task_state["tasks"][0]
                .get("conversationHistoryRevision")
                .is_none()
        );
        let next = daemon.reply("harness_resume", send("Must not resume any generation."));
        assert!(next["error"].is_string());
        assert_eq!(daemon.call(HISTORY, task())["files"], json!([]));
        assert_eq!(record(&trial), invalid);
        daemon.close();
        assert!(daemon.exit(Duration::from_secs(10)).success());
    }
    assert_eq!(rows(&trial, "seen.jsonl").len(), 2);
}

#[test]
fn conversation_inconsistent_provider_receipt_never_offers_a_new_generation() {
    let trial = Trial::new(
        json!({"steps":[{"text":"Answer"}],"result_extra":{"session_id":"other-thread"}}),
    );
    let mut daemon = trial.start();
    daemon.call("subscribe", Value::Null);
    start_turn(&mut daemon, &trial.project(), "t");
    idle(&mut daemon);
    assert_eq!(daemon.call(HISTORY, task())["files"], json!([]));
    assert_eq!(
        daemon.call(UNDO, edit(1, 0, "uncertain"))["code"],
        "engine_not_stopped"
    );
    assert_eq!(rows(&trial, "seen.jsonl").len(), 1);
}
