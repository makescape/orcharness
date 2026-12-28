//! File-return capability, receipts and refusal paths on the stdio daemon.
use super::*;

const FILES: &str = "harness_turn_attachments";

fn joined(turn: u32, revision: u32, key: &str) -> Value {
    let mut call = edit(turn, revision, key);
    call["returnAttachments"] = json!(true);
    call
}

fn read(turn: u32) -> Value {
    json!({"taskId":"t","turn":turn})
}

fn with_files(text: &str) -> (Trial, Daemon) {
    let trial = Trial::new(
        json!({"steps":[{"text":"First reply."}],"steps_next":[{"text":"Next reply."}]}),
    );
    let mut daemon = trial.start();
    assert_eq!(
        daemon.call("harness_status", Value::Null)["turnAttachmentsProtocol"],
        1
    );
    daemon.call("subscribe", Value::Null);
    let params = json!({"taskId":"t","repo":trial.project(),"placement":"folder",
    "engine":"claude-bash","permissionMode":"plan","consigne":text,
    "attachments":[
        {"name":"../reçu.txt","content":"data:text/plain;base64,YWJj"},
        {"name":"reçu.txt","content":"data:text/plain;base64,YWJk"},
        {"name":"empty.txt","content":"data:"}
    ]});
    let started = daemon.call("harness_start", params);
    assert_eq!(started["conversationHistoryRevision"], 0);
    idle(&mut daemon);
    (trial, daemon)
}

fn expected() -> Value {
    json!([
        {"name":"reçu.txt","size":3,"base64":"YWJj"},
        {"name":"reçu.txt","size":3,"base64":"YWJk"},
        {"name":"empty.txt","size":0,"base64":""}
    ])
}

#[test]
fn conversation_attachments_require_opt_in_and_restore_the_exact_editor_text() {
    let text = "Keep this example\n\nFiles attached by the user, in the task folder:\n- .orcharness-attachments/fiction/a.txt  \n";
    let (trial, daemon) = with_files(text);
    let mut daemon = restart(&trial, daemon, 0);
    let old = record(&trial);
    assert_eq!(old["conversationHistory"]["version"], 2);
    assert_eq!(old["conversationHistory"]["attachmentTurns"], json!([1]));
    assert!(!old.to_string().contains("YWJj"));
    let transcript = daemon.call("harness_transcript", task());
    assert!(
        transcript[0]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("/2-reçu.txt")
    );
    assert_eq!(daemon.call(HISTORY, task())["undo"]["prompt"], text);
    assert_eq!(daemon.call(FILES, read(1)), expected());
    let old_client = edit(1, 0, "back");
    assert_eq!(daemon.call(UNDO, old_client.clone())["code"], "unsupported");
    let mut declined = old_client.clone();
    declined["returnAttachments"] = json!(false);
    assert_eq!(daemon.call(UNDO, declined)["code"], "unsupported");
    assert_eq!(record(&trial), old);
    let request = joined(1, 0, "back");
    let done = daemon.call(UNDO, request.clone());
    assert_eq!(done["prompt"], text);
    assert_eq!(done["revision"], 1);
    assert_eq!(done["files"], "kept");
    assert_eq!(daemon.call(UNDO, request.clone()), done);
    assert!(daemon.reply(UNDO, old_client)["error"].is_string());
    let mut daemon = restart(&trial, daemon, 1);
    assert_eq!(daemon.call("harness_transcript", task()), json!([]));
    let view = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"back"}));
    assert_eq!(view["receipt"], done);
    assert_eq!(view["redo"]["prompt"], text);
    assert_eq!(daemon.call(FILES, read(1)), expected());
    assert_eq!(
        daemon.call(REDO, edit(1, 1, "again"))["code"],
        "unsupported"
    );
    let redo = daemon.call(REDO, joined(1, 1, "again"));
    assert_eq!(redo["prompt"], text);
    assert_eq!(redo["revision"], 2);
    assert_eq!(daemon.call("harness_transcript", task()), transcript);
    assert_eq!(daemon.call(UNDO, request), done);
    assert_eq!(daemon.call(FILES, read(1)), expected());
}

#[test]
fn conversation_attachments_files_only_and_no_partial_or_unverified_data() {
    let (trial, mut daemon) = with_files("");
    assert_eq!(daemon.call(HISTORY, task())["undo"]["prompt"], "");
    let original = record(&trial);
    let start = original["turnEvents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "turn.started")
        .unwrap();
    let files = &start["payload"]["editorAttachments"];
    assert_eq!(start["payload"]["editorPrompt"], "");
    assert_eq!(
        files[0]["sha256"],
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(daemon.call(FILES, read(1)), expected());
    for bad in [
        read(0),
        read(2),
        json!({"taskId":"other","turn":1}),
        json!({"taskId":"t","turn":1,"path":"reçu.txt"}),
    ] {
        assert!(daemon.reply(FILES, bad)["error"].is_string());
    }
    let second = trial.project().join(files[1]["path"].as_str().unwrap());
    for wrong in ["abc", "ab", "abde"] {
        fs::write(&second, wrong).unwrap();
        assert_eq!(
            daemon.reply(FILES, read(1))["error"],
            "The original attachments could not be verified. Attach them again."
        );
    }
    fs::remove_file(&second).unwrap();
    assert!(daemon.reply(FILES, read(1))["error"].is_string());
    let other = trial.0.join("other");
    fs::write(&other, "abd").unwrap();
    std::os::unix::fs::symlink(&other, &second).unwrap();
    assert!(daemon.reply(FILES, read(1))["error"].is_string());
    fs::remove_file(&second).unwrap();
    fs::hard_link(&other, &second).unwrap();
    assert!(daemon.reply(FILES, read(1))["error"].is_string());
    fs::remove_file(&second).unwrap();
    fs::write(&second, "abd").unwrap();
    assert_eq!(daemon.call(FILES, read(1)), expected());
    for dir in [
        second.parent().unwrap(),
        second.parent().unwrap().parent().unwrap(),
    ] {
        let moved = trial.0.join("moved");
        fs::rename(dir, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, dir).unwrap();
        assert!(daemon.reply(FILES, read(1))["error"].is_string());
        fs::remove_file(dir).unwrap();
        fs::rename(moved, dir).unwrap();
    }
    assert_eq!(daemon.call(FILES, read(1)), expected());
    assert_eq!(record(&trial), original);
    fs::rename(trial.project(), trial.0.join("saved-project")).unwrap();
    assert!(daemon.reply(FILES, read(1))["error"].is_string());
    assert!(!trial.project().exists());
    // An unavailable file has a warning on the client. The explicit
    // conversation-only edit has no dependency on that file's contents.
    assert_eq!(daemon.call(UNDO, joined(1, 0, "empty"))["prompt"], "");
}

#[test]
fn conversation_attachments_the_next_message_omits_a_hidden_batch() {
    let (trial, mut daemon) = with_files("HIDDEN_RECEIPT_TEXT");
    let old = daemon.call(UNDO, joined(1, 0, "hidden"));
    let mut daemon = restart(&trial, daemon, 1);
    let mut next = send("Continue on another topic.");
    next["expectedConversationRevision"] = json!(1);
    assert_eq!(
        daemon.call("harness_resume", next)["conversationHistoryRevision"],
        1
    );
    idle(&mut daemon);
    let log = rows(&trial, "log.jsonl");
    let prompt = log.iter().rev().find_map(|r| r["prompt"].as_str()).unwrap();
    assert!(!prompt.contains("HIDDEN_RECEIPT_TEXT") && !prompt.contains(".orcharness-attachments"));
    let mut daemon = restart(&trial, daemon, 1);
    let view = daemon.call(HISTORY, json!({"taskId":"t","idempotencyKey":"hidden"}));
    assert_eq!(view["receipt"], old);
    assert_eq!(view["turns"], json!([2]));
    assert!(view["redo"].is_null());
    assert!(daemon.reply(FILES, read(2))["error"].is_string());
    assert_eq!(daemon.call(UNDO, edit(2, 1, "text-only"))["revision"], 2);
}

#[test]
fn conversation_attachments_admission_retries_keep_a_prior_receipt_and_one_batch() {
    let (trial, mut daemon) = trial();
    let done = daemon.call(UNDO, edit(2, 0, "before-file"));
    let mut attach = send("Read this attachment.");
    attach["expectedConversationRevision"] = json!(1);
    attach["attachments"] = json!([{"name":"fruit.txt","content":"data:text/plain;base64,QQ=="}]);
    let response = daemon.call("harness_send", attach.clone());
    assert_eq!(response["conversationHistoryRevision"], 1);
    idle(&mut daemon);
    let mut daemon = restart(&trial, daemon, 1);
    let saved = record(&trial);
    assert_eq!(daemon.call("harness_send", attach.clone()), response);
    attach["attachments"][0]["content"] = json!("data:text/plain;base64,Qg==");
    assert!(daemon.reply("harness_send", attach)["error"].is_string());
    assert_eq!(record(&trial), saved);
    let view = daemon.call(
        HISTORY,
        json!({"taskId":"t","idempotencyKey":"before-file"}),
    );
    assert_eq!(view["receipt"], done);
    assert_eq!(view["files"], json!(["keep"]));
    assert_eq!(view["turns"], json!([1, 3]));
    assert_eq!(
        daemon.call(FILES, read(3)),
        json!([{"name":"fruit.txt","size":1,"base64":"QQ=="}])
    );
    assert_eq!(
        fs::read_dir(trial.project().join(".orcharness-attachments"))
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.path().is_dir())
            .count(),
        1
    );
    assert_eq!(
        daemon.call(UNDO, edit(3, 1, "after-file"))["code"],
        "unsupported"
    );
    assert_eq!(daemon.call(UNDO, joined(3, 1, "after-file"))["revision"], 2);
    let log = rows(&trial, "log.jsonl");
    let prompt = log
        .iter()
        .rev()
        .find_map(|row| row["prompt"].as_str())
        .unwrap();
    assert!(prompt.contains("CERISE") && !prompt.contains("MANGUE"));
}

#[test]
fn conversation_attachments_a_quoted_list_is_plain_text_even_with_a_real_path() {
    let (trial, mut daemon) = with_files("Message");
    let transcript = daemon.call("harness_transcript", task());
    let quote = transcript[0]["content"][0]["text"].as_str().unwrap();
    let quoted = json!({"taskId":"t","consigne":quote,"permissionMode":"plan"});
    assert_eq!(
        daemon.call("harness_send", quoted)["conversationHistoryRevision"],
        0
    );
    idle(&mut daemon);
    let mut daemon = restart(&trial, daemon, 0);
    assert!(daemon.reply(FILES, read(2))["error"].is_string());
    assert_eq!(daemon.call(UNDO, edit(2, 0, "text"))["prompt"], quote);
    assert_eq!(daemon.call(HISTORY, task())["undo"]["prompt"], "Message");
}

#[test]
fn conversation_attachments_invalid_proof_never_authorizes_a_read_or_an_edit() {
    let (trial, mut daemon) = with_files("Original");
    daemon.close();
    assert!(daemon.exit(Duration::from_secs(8)).success());
    let saved = record(&trial);
    let path = run_folder(&trial).join("session.json");
    for mutation in [
        "duplicate",
        "legacy",
        "reordered",
        "different-task",
        "different-root",
    ] {
        let mut changed = saved.clone();
        let events = changed["turnEvents"].as_array_mut().unwrap();
        let start = events
            .iter_mut()
            .find(|row| row["kind"] == "turn.started")
            .unwrap();
        match mutation {
            "duplicate" => {
                let duplicate = start.clone();
                events.push(duplicate);
            }
            "legacy" => {
                let payload = start["payload"].as_object_mut().unwrap();
                payload.remove("editorPrompt");
                payload.remove("editorAttachments");
            }
            "reordered" => {
                start["payload"]["editorAttachments"]
                    .as_array_mut()
                    .unwrap()
                    .swap(0, 1);
            }
            "different-task" => start["taskId"] = json!("other"),
            _ => start["payload"]["repo"] = json!(trial.0.join("other")),
        }
        fs::write(&path, changed.to_string()).unwrap();
        let mut daemon = trial.start();
        assert!(
            daemon.reply(FILES, read(1))["error"].is_string(),
            "{mutation}"
        );
        assert_eq!(
            daemon.call(HISTORY, task())["files"],
            json!([]),
            "{mutation}"
        );
        assert_ne!(daemon.call(UNDO, joined(1, 0, "wrong"))["status"], "done");
        daemon.close();
        assert!(daemon.exit(Duration::from_secs(8)).success());
    }
}
