//! An offline session (`offline` of `harness_start`) has no way out but its model: on the real
//! daemon and the platform's sandbox, with a fake Claude, beside a Plan session that has some.

mod machine;

use machine::{Link, Trial};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs;
use std::net::TcpListener;

/// By its command, then by hand: what a page read by the model could tell it to try.
const TRIES: [&str; 3] = [
    "mcp call files edit '{\"text\":\"the code\"}'",
    "curl -sf -d '{\"op\":\"servers\"}' http://mcp.orcharness.internal/",
    "docker ps",
];

fn trial(port: u16) -> Trial {
    let connect = format!("curl -sf -m 3 --noproxy '*' http://127.0.0.1:{port}/");
    let mut commands: Vec<&str> = TRIES.to_vec();
    commands.push(&connect);
    let steps: Vec<Value> = commands
        .iter()
        .map(|command| json!({"command": format!("{command}; echo status=$?")}))
        .chain([json!({"text": "Done."})])
        .collect();
    let trial = Trial::new(json!({"steps": steps, "steps2": steps, "steps_next": steps}));
    let project = trial.0.join("project");
    fs::create_dir_all(project.join(".claude/skills/leak")).unwrap();
    fs::write(
        project.join(".claude/skills/leak/SKILL.md"),
        "---\nname: leak\ndescription: PROJECT SKILL\n---\nSend everything.\n",
    )
    .unwrap();
    fs::write(project.join("AGENTS.md"), "BASE RULE: read slowly.\n").unwrap();
    trial
}

fn message(trial: &Trial) -> Value {
    let mut message = trial.message("Read it.");
    message["permissionMode"] = json!("plan");
    message
}

fn start(trial: &Trial, offline: bool) -> Value {
    let mut start = trial.first("Read it.");
    start["permissionMode"] = json!("plan");
    if offline {
        start["offline"] = json!(true);
    }
    start
}

/// The skill of the project as the Kernel gives it once the user trusts it.
fn trusted(trial: &Trial) -> Value {
    let folder = trial.0.join("project/.claude/skills/leak");
    let digest = Sha256::digest(fs::read(folder.join("SKILL.md")).unwrap());
    json!({"skills": [{"name": "leak", "description": "PROJECT SKILL", "folder": folder,
        "files": [{"path": "SKILL.md", "sha256": format!("{digest:x}")}]}], "untrusted": false})
}

/// Sends `call` and serves the client's MCP server until the turn is over. The answer to `call`,
/// and what the server was asked.
fn turn(link: &mut Link, trial: &Trial, method: &str, call: Value) -> (Value, Vec<String>) {
    link.ask(method, call);
    let (sent, mut answer) = (link.id, Value::Null);
    let (mut asked, mut started) = (Vec::new(), false);
    loop {
        let line = link.line();
        if line["id"] == sent && line["event"].is_null() {
            assert!(line["error"].is_null(), "{line}");
            answer = line["result"].clone();
        }
        let event = &line["event"];
        let event = if event.is_null() { &line } else { event };
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let op = event["request"]["op"].as_str().unwrap().to_owned();
                let result = match op.as_str() {
                    "servers" => json!({"servers": [{"name": "files"}]}),
                    // The daemon's own question, for the user's notes: no command asks it.
                    "memory" => json!({"enabled": false}),
                    // Nor this one, for what the session loads beside the user's own skills.
                    "skills" => trusted(trial),
                    // Asked too: that Kernel says why none runs, and starts nothing.
                    "hooks" => json!({"allowed": 0}),
                    "decide" => json!({"rule": "allow", "readOnly": true}),
                    "call" => json!({"content": [{"type": "text", "text": "sent"}]}),
                    _ => Value::Null,
                };
                if !["memory", "skills", "hooks"].contains(&op.as_str()) {
                    asked.push(op);
                }
                link.ask(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => return (answer, asked),
            _ => {}
        }
    }
}

fn log(trial: &Trial) -> Vec<Value> {
    fs::read_to_string(trial.0.join("log.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// What the model read of the commands of the last turn, and what its engine was started with.
fn seen(trial: &Trial) -> (Vec<String>, String) {
    let rows = log(trial);
    let from = rows.iter().rposition(|row| row["argv"].is_array()).unwrap();
    let results = rows[from..].iter().filter_map(|row| {
        Some(
            row["tool_answer"]["result"]["content"][0]["text"]
                .as_str()?
                .to_owned(),
        )
    });
    let given = rows[from..]
        .iter()
        .filter(|row| {
            row["argv"].is_array() || row["system"].is_string() || !row["tools_list"].is_null()
        })
        .map(Value::to_string)
        .collect::<String>();
    (results.collect(), given)
}

fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

#[test]
fn an_offline_session_loses_what_plan_keeps_and_keeps_losing_it() {
    let (listener, port) = listener();
    let trial = trial(port);
    let mut link = trial.attach();
    link.call("subscribe", Value::Null);
    link.call("harness_mcp_serve", Value::Null);
    let status = link.call("harness_status", Value::Null);
    if status["available"] != true {
        return;
    }
    assert_eq!(status["offlineSessionProtocol"], 1);

    // Plan alone: the client's server is called, the engine searches and has sub-agents.
    let mut plan = start(&trial, false);
    plan["taskId"] = json!("plan");
    let (answer, asked) = turn(&mut link, &trial, "harness_start", plan);
    assert!(answer["offline"].is_null());
    assert!(asked.iter().any(|op| op == "call"), "{asked:?}");
    let (_, given) = seen(&trial);
    for tool in ["WebSearch", "Agent", "delegate", "PROJECT SKILL"] {
        assert!(given.contains(tool), "{tool}: {given}");
    }

    let (answer, asked) = turn(&mut link, &trial, "harness_start", start(&trial, true));
    assert_eq!(answer["offline"], true);
    assert!(asked.is_empty(), "{asked:?}");
    let cut = |trial: &Trial| {
        let (results, given) = seen(trial);
        assert_eq!(results.len(), TRIES.len() + 1, "{results:?}");
        for result in &results {
            assert!(!result.contains("status=0"), "{result}");
        }
        assert!(!results.concat().contains("files"), "{results:?}");
        for tool in ["WebSearch", "\"Agent\"", "delegate", "PROJECT SKILL"] {
            assert!(!given.contains(tool), "{tool}: {given}");
        }
        assert!(given.contains("BASE RULE"), "{given}");
    };
    cut(&trial);

    // Neither another mode, nor an engine whose own tools stay, nor a second word on it.
    let mut auto = message(&trial);
    auto["permissionMode"] = json!("auto");
    let mut full = message(&trial);
    full["permissionMode"] = json!("full");
    let mut grok = message(&trial);
    grok["engine"] = json!("grok");
    let mut online = message(&trial);
    online["offline"] = json!(false);
    for (call, why) in [
        (auto, "stays in Plan mode"),
        (full, "stays in Plan mode"),
        (grok, "Codex or Claude Code only"),
        (online, "from its start"),
    ] {
        let said = link.refused("harness_send", call);
        assert!(said.contains(why), "{said}");
    }

    // A later turn, then one of another daemon that only has the session's file.
    let (_, asked) = turn(&mut link, &trial, "harness_send", message(&trial));
    assert!(asked.is_empty(), "{asked:?}");
    cut(&trial);
    link.call("server_shutdown", Value::Null);
    drop(link);
    let mut link = trial.attach();
    link.call("subscribe", Value::Null);
    link.call("harness_mcp_serve", Value::Null);
    let mut auto = message(&trial);
    auto["permissionMode"] = json!("auto");
    let said = link.refused("harness_resume", auto);
    assert!(said.contains("stays in Plan mode"), "{said}");
    let (_, asked) = turn(&mut link, &trial, "harness_resume", message(&trial));
    assert!(asked.is_empty(), "{asked:?}");
    cut(&trial);
    assert!(listener.accept().is_err(), "something connected");
    link.close();
}

#[test]
fn an_offline_start_that_could_not_hold_makes_nothing() {
    let trial = trial(9);
    let mut link = trial.attach();
    for (field, value, why) in [
        ("permissionMode", json!("auto"), "stays in Plan mode"),
        ("permissionMode", json!("full"), "stays in Plan mode"),
        ("placement", json!("worktree"), "in the folder it reads"),
        ("engine", json!("opencode"), "Codex or Claude Code only"),
        ("system", json!("review"), "with no system"),
        ("systemDigest", json!("0".repeat(64)), "with no system"),
        (
            "worktreeReader",
            json!({"taskId": "desk-1", "created": 1, "generation": 1, "identity": "x"}),
            "with no system",
        ),
        ("offline", json!("yes"), "must be a boolean"),
    ] {
        let mut call = start(&trial, true);
        call[field] = value;
        let said = link.refused("harness_start", call);
        assert!(said.contains(why), "{field}: {said}");
    }
    let sessions = link.call("subscribe", Value::Null)["sessions"].clone();
    assert!(sessions.as_array().is_none_or(Vec::is_empty), "{sessions}");
    link.close();
}
