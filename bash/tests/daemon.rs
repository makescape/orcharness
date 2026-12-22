//! The local RPC contract with a fake Claude and real Bubblewrap execution.

#![cfg(target_os = "linux")]

use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct TrialDirectory(PathBuf);

impl Drop for TrialDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Rpc(BufReader<UnixStream>);

impl Rpc {
    fn connect(socket: &Path) -> std::io::Result<Self> {
        let stream = UnixStream::connect(socket)?;
        stream.set_read_timeout(Some(Duration::from_secs(15)))?;
        stream.set_write_timeout(Some(Duration::from_secs(15)))?;
        Ok(Self(BufReader::new(stream)))
    }

    fn read(&mut self) -> Value {
        let mut line = String::new();
        assert_ne!(self.0.read_line(&mut line).unwrap(), 0, "RPC socket closed");
        serde_json::from_str(&line).unwrap()
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        let reply = self.reply(method, params);
        assert!(reply.get("error").is_none(), "{method}: {reply}");
        reply.get("result").expect("missing RPC result").clone()
    }

    fn reply(&mut self, method: &str, params: Value) -> Value {
        let request = json!({"id": 1, "method": method, "params": params});
        writeln!(self.0.get_mut(), "{request}").unwrap();
        let reply = self.read();
        assert_eq!(reply["id"], 1, "{method}: {reply}");
        reply
    }

    fn until(&mut self, kind: &str) -> Value {
        loop {
            let frame = self.read();
            if frame["event"]["type"] == kind {
                return frame["event"].clone();
            }
        }
    }

    fn finish_turn(&mut self, task: &str) -> (Value, Option<Value>) {
        let mut started = false;
        let mut answer = None;
        loop {
            let frame = self.read();
            let event = frame.get("event").expect("expected RPC notification");
            assert_eq!(event["taskId"], task);
            match (event["type"].as_str(), event["state"].as_str()) {
                (Some("status"), Some("running")) => started = true,
                (Some("status"), Some("idle")) if started => return (event.clone(), answer),
                (Some("entries"), _) => {
                    for entry in event["entries"].as_array().unwrap() {
                        if entry["role"] == "assistant" && entry["content"][0]["type"] == "text" {
                            answer = Some(entry.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

fn start_daemon(scenario: Value) -> (TrialDirectory, Daemon, PathBuf, Rpc, Rpc) {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Keep the entire socket path short enough for sockaddr_un, even with a deep checkout.
    let root = Path::new("/tmp").join(format!("orch-bash-{}-{nonce}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let trial = TrialDirectory(root);
    let project = trial.0.join("project");
    let data = trial.0.join("data");
    let home = trial.0.join("home");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&home).unwrap();
    let fake = trial.0.join("claude");
    fs::copy(
        concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py"),
        &fake,
    )
    .unwrap();
    fs::write(trial.0.join("script.json"), scenario.to_string()).unwrap();

    let mut command = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"));
    if scenario["grok"] == true {
        let grok = trial.0.join("grok");
        fs::write(&grok, include_str!("fake_grok.py")).unwrap();
        fs::set_permissions(&grok, fs::Permissions::from_mode(0o700)).unwrap();
        fs::create_dir(home.join(".grok")).unwrap();
        fs::write(home.join(".grok/auth.json"), "{}").unwrap();
        let inherited_path = std::env::var_os("PATH").unwrap_or_default();
        let path = std::env::join_paths(
            std::iter::once(trial.0.clone()).chain(std::env::split_paths(&inherited_path)),
        )
        .unwrap();
        command.env("PATH", path);
    }
    if scenario["opencode"] == true {
        let opencode = trial.0.join("opencode");
        fs::write(&opencode, include_str!("fake_opencode.py")).unwrap();
        fs::set_permissions(&opencode, fs::Permissions::from_mode(0o700)).unwrap();
        let connected =
            json!([{"id": "fake", "connections": [{"type": "credential", "id": "c1"}]}]);
        fs::write(trial.0.join("auth.json"), connected.to_string()).unwrap();
        command.env("ORCHARNESS_BASH_OPENCODE", &opencode);
    }
    let child = command
        .arg("--data")
        .arg(&data)
        .env("ORCHARNESS_BASH_CLAUDE", &fake)
        .env("HOME", &home)
        .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
        .stdin(Stdio::null())
        .spawn()
        .unwrap();
    let mut daemon = Daemon(child);
    let socket = data.join("orcharness-kerneld.sock");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut rpc = loop {
        match Rpc::connect(&socket) {
            Ok(rpc) => break rpc,
            Err(error) => {
                assert!(
                    daemon.0.try_wait().unwrap().is_none(),
                    "daemon exited: {error}"
                );
                assert!(Instant::now() < deadline, "daemon did not listen: {error}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    };
    let version = rpc.call("server_version", Value::Null);
    assert!(version.as_str().unwrap().starts_with("orcharness-bash "));
    let mut events = Rpc::connect(&socket).unwrap();
    assert_eq!(events.call("subscribe", Value::Null)["tasks"], json!([]));
    (trial, daemon, project, rpc, events)
}

#[test]
fn the_version_probe_reports_the_running_daemon_version_without_opening_data() {
    let (trial, _daemon, _project, mut rpc, _events) = start_daemon(json!({}));
    let data = trial.0.join("probe-data");
    let running = rpc.call("server_version", Value::Null);
    for args in [
        vec!["--version"],
        vec!["--version", "--data", data.to_str().unwrap()],
    ] {
        let output = Command::new(env!("CARGO_BIN_EXE_orcharness-bash"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            running.as_str().unwrap()
        );
    }
    assert!(!data.exists());
}

#[test]
fn grok_auto_runs_the_harness_command_without_native_plan_mode() {
    let (_trial, _daemon, project, mut rpc, mut events) = start_daemon(json!({"grok": true}));
    rpc.call(
        "harness_start",
        json!({"taskId": "grok-auto", "repo": project, "placement": "folder",
            "engine": "grok", "consigne": "Write the witness", "permissionMode": "auto"}),
    );
    let (idle, answer) = events.finish_turn("grok-auto");
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(
        fs::read_to_string(project.join("grok.txt")).unwrap(),
        "GROK_OK\n"
    );
    assert_eq!(answer.unwrap()["content"][0]["text"], "GROK_OK");
    let journal = rpc.call(
        "harness_journal",
        json!({"taskId":"grok-auto","kinds":["engine.grok.usage"]}),
    );
    assert_eq!(journal.as_array().unwrap().len(), 1);
    let usage = &journal[0]["payload"]["usage"];
    assert_eq!(usage["model"], "grok-fixture");
    assert_eq!(usage["totalTokens"], 7038);
    assert_eq!(usage["contextWindow"], 256000);
}

#[test]
fn opencode_runs_bash_in_bubblewrap_and_keeps_its_session_across_turns() {
    let (trial, _daemon, project, mut rpc, mut events) = start_daemon(json!({"opencode": true}));
    let engines = rpc.call("harness_engines", Value::Null);
    let opencode = engines
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "opencode")
        .unwrap();
    assert_eq!(
        (&opencode["enabled"], &opencode["provider"]),
        (&json!(true), &json!("opencode"))
    );
    assert_eq!(
        rpc.call("harness_account", json!({"provider": "opencode"}))["connected"],
        true
    );
    let models = rpc.call("harness_models", json!({"engine": "opencode"}));
    assert_eq!(
        models,
        json!([{"id": "opencode/big-pickle", "name": "opencode/big-pickle"},
        {"id": "fake/test-model", "name": "fake/test-model"},
        {"id": "fake/other", "name": "fake/other"}])
    );
    let task = "opencode-auto";
    rpc.call(
        "harness_start",
        json!({"taskId": task, "repo": project, "placement": "folder", "engine": "opencode",
            "model": "fake/test-model", "consigne": "bash witness", "permissionMode": "auto"}),
    );
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(
        fs::read_to_string(project.join("witness.txt")).unwrap(),
        "hi"
    );
    assert_eq!(answer.unwrap()["content"][0]["text"], "done: hi");
    // OpenCode names the session on the first turn (the fake: `ses_fake`), the next
    // turn continues it.
    let session = |trial: &TrialDirectory| {
        let seen: Value =
            serde_json::from_str(&fs::read_to_string(trial.0.join("observed.json")).unwrap())
                .unwrap();
        let args = seen["args"].as_array().unwrap().clone();
        let at = args.iter().position(|a| a == "--session");
        (at.map(|at| args[at + 1].clone()), args[6].clone())
    };
    let (first, model) = session(&trial);
    assert_eq!(first, None);
    assert_eq!(model, "fake/test-model");
    let context = rpc.call(
        "harness_journal",
        json!({"taskId": task, "kinds": ["engine.opencode.context"]}),
    );
    assert_eq!(
        context[0]["payload"],
        json!({"measured": true, "used": 324, "size": null})
    );
    rpc.call(
        "harness_send",
        json!({"taskId": task, "consigne": "bash again", "permissionMode": "auto"}),
    );
    let (idle, _) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(session(&trial).0, Some(json!("ses_fake")));
}

#[test]
fn bash_switches_engines_in_one_session_with_the_complete_fitting_prompt() {
    let (trial, _daemon, project, mut rpc, mut events) = start_daemon(json!({
        "grok": true,
        "steps": [{"text": "CLAUDE_WITNESS"}],
    }));
    assert_eq!(
        rpc.call("harness_status", Value::Null)["engineSwitchProtocol"],
        1
    );
    let task = "engine-switch";
    let prompt = format!("EARLY {} LATE-HANDOFF-MARKER", "body ".repeat(600));
    rpc.call(
        "harness_start",
        json!({
            "taskId": task, "repo": project, "placement": "folder", "engine": "claude",
            "consigne": prompt, "permissionMode": "full"
        }),
    );
    let (idle, _) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    rpc.call(
        "harness_send",
        json!({
            "taskId": task, "engine": "grok", "consigne": "Continue", "permissionMode": "full"
        }),
    );
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(answer.unwrap()["content"][0]["text"], "GROK_OK");
    assert_eq!(
        fs::read_to_string(project.join("grok.txt")).unwrap(),
        "GROK_OK\n"
    );
    let history = fs::read_to_string(trial.0.join("grok-system.log")).unwrap();
    assert!(history.contains(&prompt) && history.contains("CLAUDE_WITNESS"));
    rpc.call(
        "harness_send",
        json!({
            "taskId": task, "consigne": "Check the work", "permissionMode": "full"
        }),
    );
    let (idle, _) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    let history = fs::read_to_string(trial.0.join("grok-system.log")).unwrap();
    assert!(
        history.contains(&prompt),
        "the following turn lost the handoff"
    );
    let changes = rpc.call(
        "harness_journal",
        json!({"taskId": task, "kind": "task.engine_changed"}),
    );
    assert_eq!(changes.as_array().unwrap().len(), 1);
    assert_eq!(changes[0]["payload"]["to"], "grok");
    let turns = rpc.call(
        "harness_journal",
        json!({"taskId": task, "kind": "turn.started"}),
    );
    assert_eq!(turns.as_array().unwrap().len(), 3);
}

#[test]
fn daemon_runs_resumes_and_stops_a_bash_session_over_rpc() {
    let scenario = json!({
        "steps": [{"command": "echo first > first.txt; echo first-tool-preview"}, {"text": "First turn done."}],
        "steps2": [
            {"command": "if test -f resumed.txt; then touch stopping && sleep 30 && touch too-late; else cat first.txt > resumed.txt; fi"},
            {"text": "Resumed turn done."}
        ]
    });
    let (trial, mut daemon, project, mut rpc, mut events) = start_daemon(scenario);
    let socket = trial.0.join("data/orcharness-kerneld.sock");
    let task = "test-bash-rpc";
    let model = "claude-fake-rpc";
    assert_eq!(rpc.call("harness_status", json!({}))["workersProtocol"], 0);
    for method in ["harness_prepare", "harness_start", "harness_resume"] {
        let refused = rpc.reply(method, json!({
            "taskId": task, "repo": project, "engine": "claude-bash", "placement": "folder",
            "permissionMode": "full", "consigne": "Write first.txt", "model": model, "workers": true
        }));
        assert!(
            refused["error"]
                .to_string()
                .contains("Writing workers are unavailable"),
            "{refused}"
        );
    }
    assert!(!project.join("first.txt").exists());
    let absent = rpc.reply("harness_transcript", json!({"taskId": task}));
    assert!(
        absent["error"].to_string().contains("Unknown Bash session"),
        "{absent}"
    );
    let started = rpc.call(
        "harness_start",
        json!({
            "taskId": task, "repo": project, "engine": "claude-bash", "placement": "folder",
            "permissionMode": "full", "consigne": "Write first.txt", "model": model
        }),
    );
    assert_eq!(started["taskId"], task);
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(answer.unwrap()["content"][0]["text"], "First turn done.");
    let first = rpc.call("harness_transcript", json!({"taskId": task}));
    assert!(first.as_array().unwrap().iter().any(|entry| {
        let block = &entry["content"][0];
        block["type"] == "tool_result"
            && block["output"]
                .as_str()
                .is_some_and(|text| text.contains("first-tool-preview"))
    }));

    let continued = rpc.call(
        "harness_send",
        json!({
            "taskId": task, "permissionMode": "full", "consigne": "Copy first.txt to resumed.txt"
        }),
    );
    assert_eq!(continued["taskId"], task);
    let (idle, answer) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(answer.unwrap()["content"][0]["text"], "Resumed turn done.");
    assert_eq!(
        fs::read_to_string(project.join("resumed.txt")).unwrap(),
        "first\n"
    );

    let journal = rpc.call("harness_journal", json!({"taskId": task}));
    let last_turn = journal
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["turn"] == 2);
    let budget = last_turn
        .clone()
        .find(|entry| entry["kind"] == "budget.usage")
        .unwrap();
    let context = last_turn
        .clone()
        .find(|row| row["kind"] == "engine.claude.context")
        .unwrap();
    // The latest request, including the read and created cache. Never the sum of both.
    assert_eq!(context["payload"]["usedTokens"], 3 + 200 + 50 + 5);
    assert_eq!(
        budget["payload"]["models"][0],
        json!({
            "model": model, "input": 6, "output": 25, "cacheRead": 300, "cacheWrite": 100
        })
    );
    assert_eq!(
        last_turn
            .filter(|entry| entry["kind"] == "tool.requested")
            .count(),
        1
    );

    rpc.call(
        "harness_send",
        json!({
            "taskId": task, "permissionMode": "full", "consigne": "Start the long command"
        }),
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    while !project.join("stopping").exists() {
        assert!(
            Instant::now() < deadline,
            "the long Bash command did not start"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let during = rpc.call("harness_transcript", json!({"taskId": task}));
    let mut again = Rpc::connect(&socket).unwrap();
    assert_eq!(
        again.call("subscribe", Value::Null)["tasks"][0]["state"],
        "running"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut transcript = during;
    while !transcript
        .as_array()
        .unwrap()
        .iter()
        .any(|entry| entry["turn"] == 3 && entry["content"][0]["type"] == "tool_use")
    {
        assert!(
            Instant::now() < deadline,
            "the running tool did not reach the transcript"
        );
        std::thread::sleep(Duration::from_millis(20));
        transcript = rpc.call("harness_transcript", json!({"taskId": task}));
    }
    drop(again);
    rpc.call("harness_stop", json!({"taskId": task}));
    let (_, answer) = events.finish_turn(task);
    assert!(
        answer.is_none(),
        "stopped turn produced an answer: {answer:?}"
    );
    assert!(!project.join("too-late").exists());
    let interrupted = rpc.call("harness_transcript", json!({"taskId": task}));
    assert!(
        interrupted.as_array().unwrap().iter().any(|entry| {
            entry["turn"] == 3 && entry["content"][0]["kind"] == "turn.interrupted"
        })
    );
    rpc.call("harness_close", json!({"taskId": task}));
    rpc.call("server_shutdown", Value::Null);

    let deadline = Instant::now() + Duration::from_secs(10);
    let exit = loop {
        if let Some(exit) = daemon.0.try_wait().unwrap() {
            break exit;
        }
        assert!(Instant::now() < deadline, "daemon did not shut down");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(exit.success(), "{exit}");
    assert!(!socket.exists());
}

#[test]
fn plan_auto_and_yolo_enforce_their_project_and_network_permissions() {
    let scenario = json!({
        "steps": [{
            "command": "cat seed.txt >/tmp/seed && cmp seed.txt /tmp/seed || exit 34; touch changed; result=$?; curl -sS -m 8 https://example.invalid/ 2>&1; exit \"$result\""
        }, {"text": "Done."}],
    });
    let (trial, _daemon, project, mut rpc, mut events) = start_daemon(scenario);
    fs::write(project.join("seed.txt"), "readable seed\n").unwrap();
    let start = |rpc: &mut Rpc, task: &str, mode: &str| {
        rpc.call("harness_start", json!({
            "taskId": task, "repo": project, "consigne": "Check permissions", "permissionMode": mode,
        }));
    };
    start(&mut rpc, "plan", "plan");
    let (idle, _) = events.finish_turn("plan");
    assert!(idle["error"].is_null(), "{idle}");
    assert!(
        !project.join("changed").exists(),
        "Plan changed the project"
    );

    start(&mut rpc, "auto-denied", "auto");
    let card = events.until("card")["card"].clone();
    let id = card["id"].as_str().unwrap();
    assert_eq!(card["taskId"], "auto-denied");
    assert_eq!(card["kind"], "host_call");
    assert_eq!(
        card["input"],
        json!({"host":"example.invalid", "port":443, "allowForTurn":true})
    );
    assert_eq!(card["groupable"], false);
    let mut observer = Rpc::connect(&trial.0.join("data/orcharness-kerneld.sock")).unwrap();
    assert_eq!(
        observer.call("subscribe", Value::Null)["cards"],
        json!([card])
    );
    assert!(
        project.join("changed").exists(),
        "Auto could not write in the project"
    );
    let wrong_scope = rpc.reply(
        "harness_answer",
        json!({"cardId":id, "scope":"task", "decision":"allow"}),
    );
    assert!(wrong_scope.get("error").is_some());
    rpc.call(
        "harness_answer",
        json!({"cardId":id, "scope":"once", "decision":"deny"}),
    );
    assert_eq!(events.until("cardClosed")["cardId"], id);
    assert_eq!(events.until("status")["state"], "idle");

    start(&mut rpc, "auto-allowed", "auto");
    let next = events.until("card")["card"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_ne!(id, next);
    rpc.call(
        "harness_answer",
        json!({"cardId":next, "scope":"once", "decision":"allow"}),
    );
    assert_eq!(events.until("cardClosed")["cardId"], next);
    assert_eq!(events.until("status")["state"], "idle");

    start(&mut rpc, "auto-stopped", "auto");
    let stopped = events.until("card")["card"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    rpc.call("harness_stop", json!({"taskId":"auto-stopped"}));
    assert_eq!(events.until("cardClosed")["cardId"], stopped);
    assert_eq!(events.until("status")["state"], "idle");
    assert!(
        rpc.reply(
            "harness_answer",
            json!({"cardId":stopped,"scope":"once","decision":"allow"})
        )
        .get("error")
        .is_some()
    );

    fs::remove_file(project.join("changed")).unwrap();
    start(&mut rpc, "yolo", "full");
    let (idle, _) = events.finish_turn("yolo");
    assert!(idle["error"].is_null(), "{idle}");
    assert!(
        project.join("changed").exists(),
        "YOLO could not write in the project"
    );

    let records = |task: &str| -> Vec<Value> {
        fs::read_dir(trial.0.join("data"))
            .unwrap()
            .flatten()
            .find_map(|dir| {
                let session: Value =
                    serde_json::from_slice(&fs::read(dir.path().join("session.json")).ok()?)
                        .ok()?;
                (session["taskId"] == task).then(|| {
                    fs::read_to_string(dir.path().join("1.jsonl"))
                        .unwrap()
                        .lines()
                        .map(|line| serde_json::from_str(line).unwrap())
                        .collect()
                })
            })
            .unwrap()
    };
    let plan = records("plan");
    assert!(
        plan.iter()
            .any(|entry| entry["role"] == "tool" && entry["exit_code"] == 1),
        "{plan:?}"
    );
    for (task, decision, reason) in [
        ("plan", "denied", "host not allowed"),
        ("auto-denied", "denied", "refused by the user for this turn"),
        ("auto-allowed", "allowed", "user approved HTTPS tunnel"),
        ("yolo", "denied", "host not allowed"),
    ] {
        assert!(
            records(task).iter().any(|entry| entry["role"] == "proxy"
                && entry["decision"] == decision
                && entry["reason"] == reason),
            "{task}"
        );
    }
}

#[test]
fn worktree_keeps_changes_separate_and_protects_git_and_local_secrets() {
    let scenario = json!({"steps": [{"command": "test ! -s .env && \
        ! (printf tamper >> .git) && printf 'changed\\n' > tracked.txt && \
        printf 'new\\n' > added.txt"}, {"text": "Finished."}]});
    let (_trial, _daemon, project, mut rpc, mut events) = start_daemon(scenario);
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .current_dir(&project)
                .args(args)
                .output()
                .unwrap()
                .status
                .success()
        );
    };
    git(&["init", "-q"]);
    fs::write(project.join(".env"), "LOCAL=fixture-secret\n").unwrap();
    fs::write(project.join("tracked.txt"), "original\n").unwrap();
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "-qm",
        "Initial",
    ]);
    let task = "worktree-diff";
    rpc.call(
        "harness_start",
        json!({"taskId": task, "repo": project, "placement": "worktree",
        "consigne": "Change tracked.txt and add a file", "permissionMode": "auto"}),
    );
    let (idle, _) = events.finish_turn(task);
    assert!(idle["error"].is_null(), "{idle}");
    assert_eq!(
        fs::read_to_string(project.join("tracked.txt")).unwrap(),
        "original\n"
    );
    assert!(!project.join("added.txt").exists());
    let changes = rpc.call("harness_changes", json!({"taskId": task}));
    let files = changes["files"].as_array().unwrap();
    assert_eq!(files.len(), 2, "{changes}");
    assert!(
        files
            .iter()
            .any(|file| file["path"] == "tracked.txt" && file["add"] == 1 && file["del"] == 1)
    );
    assert!(
        files
            .iter()
            .any(|file| file["path"] == "added.txt" && file["status"] == "A" && file["add"] == 1)
    );
    assert!(!changes.to_string().contains("fixture-secret"));
}

#[test]
fn attended_titles_run_in_parallel_and_keep_the_main_request_context() {
    for (mode, attended) in [("ok", true), ("ok", false), ("fail", true), ("hang", true)] {
        let (trial, mut daemon, project, mut rpc, mut events) = start_daemon(json!({
            "title": mode, "gate_main": true,
            "steps": [{"text": "Main answer"}], "steps2": [{"text": "Second answer"}],
            "result_extra": {"total_cost_usd": 0.02},
        }));
        let login = trial.0.join("account");
        fs::create_dir(&login).unwrap();
        let task = "title-test";
        rpc.call("harness_start", json!({
            "taskId": task, "repo": project, "consigne": "Réparer les titres",
            "engine": "claude-bash", "permissionMode": "plan",
            "attended": attended, "unattended": !attended, "account": "work", "accountHome": login,
        }));
        let journal = |rpc: &mut Rpc, kind: &str| {
            rpc.call("harness_journal", json!({"taskId": task, "kind": kind}))
        };
        let launches = || {
            fs::read_to_string(trial.0.join("log.jsonl"))
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|row| row.get("title_prompt").is_some())
                .collect::<Vec<_>>()
        };
        let success = mode == "ok" && attended;
        if success {
            assert_eq!(events.until("status")["state"], "running");
            let change = events.until("sessionMetadataChanged");
            assert_eq!(change["title"], "Réparer les titres");
            assert_eq!(journal(&mut rpc, "task.title_set")[0]["seq"], change["seq"]);
            let mut snapshot = Rpc::connect(&trial.0.join("data/orcharness-kerneld.sock")).unwrap();
            assert_eq!(
                snapshot.call("subscribe", Value::Null)["tasks"][0]["title"],
                "Réparer les titres"
            );
        } else if attended {
            let deadline = Instant::now() + Duration::from_secs(5);
            while if mode == "hang" {
                launches().is_empty()
            } else {
                journal(&mut rpc, "task.title_generation_failed") == json!([])
            } {
                assert!(Instant::now() < deadline, "title did not reach {mode}");
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        fs::write(trial.0.join("release"), "").unwrap();
        let idle = if success {
            events.until("status")
        } else {
            events.finish_turn(task).0
        };
        assert_eq!(idle["state"], "idle");
        assert!(idle["error"].is_null(), "{idle}");
        assert_eq!(
            journal(&mut rpc, "engine.claude.context")
                .as_array()
                .unwrap()
                .len(),
            1
        );
        if attended && mode != "hang" {
            let budget = journal(&mut rpc, "budget.usage");
            let rows = budget.as_array().unwrap();
            assert_eq!(rows.len(), 2);
            assert!((rows[0]["payload"]["usd"].as_f64().unwrap() - 0.021).abs() < 1e-9);
            assert!(
                rows.iter()
                    .any(|row| row["payload"]["source"] == "session_title"
                        && row["payload"]["added"]["usd"] == 0.001)
            );
        }
        rpc.call("harness_send", json!({
            "taskId": task, "consigne": "Deuxième message", "permissionMode": "plan", "attended": true,
        }));
        assert!(events.finish_turn(task).0["error"].is_null());
        let launches = launches();
        // Asked for once, for the first message, as soon as someone is there to read it.
        assert_eq!(launches.len(), 1);
        assert_eq!(launches[0]["title_prompt"], "Réparer les titres");
        assert_eq!(launches[0]["account_home"], login.to_str().unwrap());
        assert_eq!(launches[0]["empty_cwd"], true);
        rpc.call("server_shutdown", Value::Null);
        assert!(daemon.0.wait().unwrap().success());
        if mode == "hang" {
            let pid = launches[0]["pid"].as_u64().unwrap();
            assert!(!Path::new("/proc").join(pid.to_string()).exists());
        }
    }
}
