//! A session that goes on in a conversation of the machine's own Claude Code or Codex
//! (`nativeImport` of `harness_start`), on the real daemon, stopped and killed: with the refusals
//! and the guarantees of `docs/agents/native-import.md`, which are the Kernel's. The machine, its
//! home and its engines are the test's: no model runs, and no conversation of the user is read.

mod machine;

use machine::{Link, Trial, program, until};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const SOURCE: &str = "b5e86387-c62b-4f07-9d59-c199316e9574";
const WORD: &str = "Keep the word APRICOT.";

fn claude() -> Trial {
    let trial = Trial::new(json!({
        "auth": {"loggedIn": true, "orgId": "org-1"},
        "steps": [{"text": "APRICOT"}], "steps2": [{"text": "Still APRICOT"}],
        "result_extra": {"total_cost_usd": 5.25},
    }));
    sign_in(&trial, "person-1");
    converse(
        &trial,
        &[
            owner("person-1"),
            said(&trial, "project", WORD),
            json!({"type": "cost-state", "sessionId": SOURCE, "totalCostUSD": 5.0}),
        ],
    );
    trial
}

fn sign_in(trial: &Trial, account: &str) {
    let profile = json!({"oauthAccount": {"accountUuid": account, "organizationUuid": "org-1",
        "emailAddress": "someone@example.test"}});
    fs::write(trial.0.join("home/.claude.json"), profile.to_string()).unwrap();
}

fn owner(account: &str) -> Value {
    json!({"type": "session-owner", "accountUuid": account, "organizationUuid": "org-1",
        "sessionId": SOURCE})
}

fn said(trial: &Trial, folder: &str, text: &str) -> Value {
    json!({"type": "user", "sessionId": SOURCE, "cwd": trial.0.join(folder),
        "message": {"role": "user", "content": text}})
}

fn source(trial: &Trial) -> PathBuf {
    let folder = trial.0.join("home/.claude/projects/-project");
    folder.join(format!("{SOURCE}.jsonl"))
}

fn write(file: &PathBuf, rows: &[Value]) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        file,
        rows.iter()
            .map(|row| format!("{row}\n"))
            .collect::<String>(),
    )
    .unwrap();
}

fn converse(trial: &Trial, rows: &[Value]) {
    write(&source(trial), rows);
}

fn revision(file: &PathBuf) -> String {
    format!("{:x}", Sha256::digest(fs::read(file).unwrap()))
}

fn check(trial: &Trial, link: &mut Link, provider: &str, file: &PathBuf) -> Value {
    let conversation =
        json!({"provider": provider, "externalId": SOURCE, "revision": revision(file)});
    link.call(
        "harness_native_import_check",
        json!({"repo": trial.0.join("project"), "engine": provider, "nativeImport": conversation}),
    )
}

/// The start of `task` in the conversation, as a client sends it after the check.
fn start(trial: &Trial, link: &mut Link, task: &str, provider: &str, file: &PathBuf) -> Value {
    let checked = check(trial, link, provider, file);
    let mut start = trial.first("Which word?");
    start["taskId"] = json!(task);
    start["engine"] = json!(provider);
    start["idempotencyKey"] = json!(format!("key-{task}"));
    let binding = checked["accountBinding"].as_str().map(str::to_owned);
    start["nativeImport"] = json!({"provider": provider, "externalId": SOURCE,
        "revision": revision(file), "accountBinding": binding.unwrap_or("0".repeat(64))});
    start
}

fn message(trial: &Trial, task: &str, text: &str) -> Value {
    let mut message = trial.message(text);
    message["taskId"] = json!(task);
    message
}

fn logged(trial: &Trial, name: &str, key: &str) -> Vec<Value> {
    let log = fs::read_to_string(trial.0.join(name)).unwrap_or_default();
    let rows = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    rows.filter(|row| row.get(key).is_some())
        .map(|row| row[key].clone())
        .collect()
}

fn state(link: &mut Link, task: &str) -> Value {
    let tasks = link.call("subscribe", Value::Null)["tasks"].clone();
    let found = tasks
        .as_array()
        .unwrap()
        .iter()
        .find(|view| view["taskId"] == task);
    found.unwrap_or(&Value::Null)["state"].clone()
}

fn idle(link: &mut Link, task: &str) {
    until("the turn did not end", || state(link, task) != "running");
}

fn code(answer: &Value) -> &str {
    let refused = &answer["nativeImportRefused"];
    assert!(refused["reason"].is_string(), "{answer}");
    refused["code"].as_str().unwrap()
}

fn kill(trial: &Trial) {
    let daemons = trial.daemons();
    assert!(!daemons.is_empty());
    // Together: what a daemon started ends by itself once it is gone.
    let mut kill = Command::new("kill");
    kill.arg("-9").args(daemons.iter().map(u32::to_string));
    let _ = kill.stderr(Stdio::null()).status().unwrap();
    until("the daemon is still there", || trial.daemons().is_empty());
}

#[test]
fn a_claude_conversation_goes_on_once_and_stays_as_it_was() {
    let trial = claude();
    let file = source(&trial);
    let before = revision(&file);
    let mut link = trial.attach();
    let status = link.call("harness_status", Value::Null);
    assert_eq!(status["nativeImportProtocol"], 1);
    assert_eq!(
        status["nativeImportProviders"],
        json!([
        {"provider": "claude", "resumable": true}, {"provider": "codex", "resumable": true}])
    );
    let checked = check(&trial, &mut link, "claude", &file);
    assert_eq!(checked["status"], "ready", "{checked}");
    assert_eq!(checked["origin"], json!(trial.0.join("project")));
    assert!(!checked.to_string().contains("example.test"));

    let first = start(&trial, &mut link, "a", "claude", &file);
    let ack = link.call("harness_start", first.clone());
    assert_eq!(link.call("harness_start", first.clone()), ack);
    idle(&mut link, "a");
    assert_eq!(logged(&trial, "log.jsonl", "history"), [json!([WORD])]);
    let session = logged(&trial, "log.jsonl", "session")[0].clone();
    let forked = logged(&trial, "log.jsonl", "forked")[0].clone();
    assert!(
        forked
            .as_str()
            .unwrap()
            .starts_with(trial.data().to_str().unwrap())
    );
    let prompt = logged(&trial, "log.jsonl", "prompt")[0].to_string();
    assert!(prompt.contains("held outside this harness") && prompt.contains("Which word?"));
    // The 5 $ spent in the user's CLI are not this session's.
    let usage = link.call(
        "harness_journal",
        json!({"taskId": "a", "kind": "budget.usage"}),
    );
    assert_eq!(usage[0]["payload"]["usd"], 0.25, "{usage}");

    let second = start(&trial, &mut link, "b", "claude", &file);
    let other = link.call("harness_start", second.clone());
    assert_eq!(
        (code(&other), &other["nativeImportRefused"]["taskId"]),
        ("already_adopted", &json!("a"))
    );
    // Another login could not read it, and its message changes nothing.
    let mut switched = message(&trial, "a", "Elsewhere");
    switched["engine"] = json!("codex");
    assert!(
        link.refused("harness_send", switched)
            .contains("imported conversation")
    );

    link.call("server_shutdown", Value::Null);
    until("the daemon is still there", || trial.daemons().is_empty());
    let mut link = trial.attach();
    assert_eq!(link.call("harness_start", first), ack);
    assert_eq!(code(&link.call("harness_start", second)), "already_adopted");
    assert_eq!(logged(&trial, "log.jsonl", "prompt").len(), 1);
    link.call("harness_send", message(&trial, "a", "And now?"));
    idle(&mut link, "a");
    // The request for a title is a launch too.
    let launches = logged(&trial, "seen.jsonl", "args");
    let resumed = |args: &&Value| args.as_array().unwrap().contains(&json!("--resume"));
    let launches: Vec<_> = launches.iter().filter(resumed).collect();
    assert_eq!(launches.len(), 2);
    let last = launches[1].as_array().unwrap();
    let at = last.iter().position(|arg| arg == "--resume").unwrap();
    assert_eq!(last[at + 1], session, "its own session, by its id");
    assert!(!last.contains(&json!("--fork-session")));
    assert_eq!(revision(&file), before, "the original was only read");

    // Deleted, it leaves the original alone, and free.
    link.call("harness_delete", json!({"taskId": "a"}));
    assert!(!PathBuf::from(forked.as_str().unwrap()).exists());
    assert_eq!(revision(&file), before);
    assert_eq!(check(&trial, &mut link, "claude", &file)["status"], "ready");
}

#[test]
fn each_refusal_has_its_code_and_starts_nothing() {
    let trial = claude();
    let file = source(&trial);
    let mut link = trial.attach();
    let first = start(&trial, &mut link, "a", "claude", &file);
    let with = |field: &str, value: Value| {
        let mut other = first.clone();
        other["nativeImport"][field] = value;
        other
    };
    for (start, expected) in [
        (with("revision", json!("0".repeat(64))), "source_changed"),
        (
            with("externalId", json!("00000000-c62b-4f07-9d59-c199316e9574")),
            "not_found",
        ),
        (with("provider", json!("codex")), "engine_unsupported"),
        (
            with("accountBinding", json!("1".repeat(64))),
            "other_account",
        ),
    ] {
        assert_eq!(code(&link.call("harness_start", start)), expected);
    }
    let unchecked = link.refused("harness_start", with("accountBinding", Value::Null));
    assert!(
        unchecked.contains("harness_native_import_check"),
        "{unchecked}"
    );
    fs::create_dir(trial.0.join("elsewhere")).unwrap();
    let mut elsewhere = first.clone();
    elsewhere["repo"] = json!(trial.0.join("elsewhere"));
    assert_eq!(
        code(&link.call("harness_start", elsewhere)),
        "other_project"
    );
    sign_in(&trial, "person-2");
    assert_eq!(
        code(&link.call("harness_start", first.clone())),
        "other_account"
    );
    sign_in(&trial, "person-1");
    let original = fs::read(&file).unwrap();
    converse(&trial, &[said(&trial, "project", WORD)]);
    assert_eq!(
        check(&trial, &mut link, "claude", &file)["code"],
        "account_unverified"
    );
    fs::write(&file, original).unwrap();

    assert_eq!(link.call("subscribe", Value::Null)["tasks"], json!([]));
    assert!(logged(&trial, "log.jsonl", "prompt").is_empty());
    // The very same request, once nothing opposes it any more.
    link.call("harness_start", first);
    idle(&mut link, "a");
    assert_eq!(logged(&trial, "log.jsonl", "history"), [json!([WORD])]);
}

#[test]
fn a_conversation_that_does_not_load_fails_and_the_next_message_tries_it_again() {
    let trial = claude();
    let file = source(&trial);
    fs::write(trial.0.join("unloadable"), "").unwrap();
    let mut link = trial.attach();
    let first = start(&trial, &mut link, "a", "claude", &file);
    link.call("harness_start", first);
    idle(&mut link, "a");
    assert!(
        logged(&trial, "log.jsonl", "prompt").is_empty(),
        "no message without it"
    );
    let thread = link
        .call("harness_transcript", json!({"taskId": "a"}))
        .to_string();
    assert!(!thread.contains("APRICOT"), "{thread}");
    fs::remove_file(trial.0.join("unloadable")).unwrap();
    link.call("harness_send", message(&trial, "a", "Again"));
    idle(&mut link, "a");
    assert_eq!(logged(&trial, "log.jsonl", "history"), [json!([WORD])]);
    assert_eq!(logged(&trial, "log.jsonl", "prompt").len(), 1);
}

#[test]
fn a_daemon_killed_before_the_message_left_gives_the_conversation_to_the_next_start() {
    let trial = claude();
    let file = source(&trial);
    // Claude Code starts, and never answers: its first message cannot leave.
    let script = trial.0.join("script.json");
    let scenario = fs::read_to_string(&script).unwrap();
    let mut hung: Value = serde_json::from_str(&scenario).unwrap();
    hung["hang_init"] = json!(true);
    let mut link = trial.attach();
    let first = start(&trial, &mut link, "a", "claude", &file);
    fs::write(&script, hung.to_string()).unwrap();
    link.call("harness_start", first.clone());
    until("Claude Code did not start", || {
        !logged(&trial, "log.jsonl", "forked").is_empty()
    });
    kill(&trial);
    drop(link);
    fs::write(&script, scenario).unwrap();

    let mut link = trial.attach();
    let error = link.refused("harness_start", first);
    assert!(error.contains("stopped before its first turn"), "{error}");
    let second = start(&trial, &mut link, "b", "claude", &file);
    link.call("harness_start", second);
    idle(&mut link, "b");
    assert_eq!(logged(&trial, "log.jsonl", "prompt").len(), 1);
    let error = link.refused("harness_send", message(&trial, "a", "Which word?"));
    assert!(error.contains("Another session goes on"), "{error}");
}

/// Codex takes no file back with our tools: a thread of ours starts with the items it holds.
#[test]
fn a_codex_conversation_goes_on_in_a_thread_with_our_tools() {
    let trial = Trial::new(json!({"steps": []}));
    let bin = trial.0.join("home/.local/bin");
    fs::create_dir_all(&bin).unwrap();
    program(&bin.join("codex"), include_str!("fake_codex.py"));
    let options = bin.join("options.json");
    let account = json!({"account": {"userId": "user-1",
        "workspaceRouting": {"chatgptAccountId": "workspace-1"}}});
    let mut refusing = account.clone();
    refusing["refuse_items"] = json!(true);
    fs::write(&options, refusing.to_string()).unwrap();
    fs::write(
        bin.join("scenario.json"),
        json!([{"answer": "APRICOT"}]).to_string(),
    )
    .unwrap();
    let user = json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": WORD}]});
    let call =
        json!({"type": "function_call", "name": "exec_command", "arguments": "{}", "call_id": "c"});
    let result = json!({"type": "function_call_output", "call_id": "c", "output": "done"});
    let item = |payload: &Value| json!({"type": "response_item", "payload": payload});
    let file = trial.0.join(format!(
        "home/.codex/sessions/2026/12/28/rollout-2026-12-28T00-00-00-{SOURCE}.jsonl"
    ));
    write(
        &file,
        &[
            json!({"type": "session_meta", "payload": {"id": SOURCE, "cwd": trial.0.join("project"),
            "creator_account_id": "workspace-1", "creator_user_id": "user-1"}}),
            item(&json!({"type": "additional_tools", "role": "developer", "tools": []})),
            item(&user),
            item(&call),
            item(&result),
        ],
    );
    fs::write(trial.0.join("home/.codex/auth.json"), "{}").unwrap();
    let before = revision(&file);
    let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
    let mut link = trial.attach_with(|command| {
        command.env("PATH", &path);
    });
    let first = start(&trial, &mut link, "a", "codex", &file);
    let log = "home/.local/bin/codex.log";
    link.call("harness_start", first);
    idle(&mut link, "a");
    // Without its items there is no conversation to go on in: nothing is sent.
    assert!(logged(&trial, log, "input").is_empty());

    fs::write(&options, account.to_string()).unwrap();
    link.call("harness_send", message(&trial, "a", "Which word?"));
    idle(&mut link, "a");
    let threads = logged(&trial, log, "thread");
    assert_eq!(
        threads,
        ["thread/start", "thread/start"],
        "never one left without them"
    );
    assert!(
        logged(&trial, log, "tools")
            .iter()
            .all(|tools| tools[0] == "bash")
    );
    assert_eq!(logged(&trial, log, "items"), [json!([user, call, result])]);
    link.call("harness_send", message(&trial, "a", "And now?"));
    idle(&mut link, "a");
    assert_eq!(
        logged(&trial, log, "thread").last().unwrap(),
        "thread/resume"
    );
    assert_eq!(logged(&trial, log, "items").len(), 1);
    assert_eq!(logged(&trial, log, "input").len(), 2);
    assert_eq!(revision(&file), before);
}
