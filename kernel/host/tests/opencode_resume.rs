//! A closed OpenCode task reopened through the daemon (`harness_close`, then
//! `harness_resume` on a new `orcharness-kerneld`) goes on in its own session: `session/load`,
//! whatever the runtime options, never a recap in a new session. Once with the scripted
//! ACP agent of `orcharness-kernel-engine-acp` standing for OpenCode, once with the real
//! OpenCode the contract validates (`ORCHARNESS_KERNEL_OPENCODE`, skipped unless it is that
//! version, failed then under `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`).
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");
const TASK: &str = "desk-opencode-resume";
const WAIT: Duration = Duration::from_secs(180);

/// The daemon's stdin, closed to end it as a window that goes away does.
#[derive(Clone)]
struct Input(Arc<Mutex<Option<ChildStdin>>>);

impl Write for Input {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        match self.0.lock().unwrap().as_mut() {
            Some(input) => input.write(bytes),
            None => Err(std::io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        match self.0.lock().unwrap().as_mut() {
            Some(input) => input.flush(),
            None => Ok(()),
        }
    }
}

/// `orcharness-kerneld --stdio` with `ORCHARNESS_KERNEL_OPENCODE` set for it alone.
struct Daemon {
    child: Child,
    input: Input,
    client: Arc<Client>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn start(data: &Path, opencode: &Path) -> Self {
        Self::spawn(Command::new(ORCHARNESS_KERNELD), data, opencode)
    }

    fn spawn(mut command: Command, data: &Path, opencode: &Path) -> Self {
        let mut child = command
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(data)
            .env("ORCHARNESS_KERNEL_OPENCODE", opencode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = Input(Arc::new(Mutex::new(child.stdin.take())));
        let client = Arc::new(Client::new(input.clone(), local::PEER));
        let output = child.stdout.take().unwrap();
        let reader = Arc::clone(&client);
        std::thread::spawn(move || reader.read(output, |_| {}));
        Self {
            child,
            input,
            client,
        }
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.client
            .call(method, params, CALL_LIMIT)
            .unwrap_or_else(|error| panic!("{method} : {error}"))
    }

    fn events_for(&self, task: &str) -> Vec<Value> {
        let mut events = self.call("harness_journal", json!({ "limit": 500, "taskId": task }));
        let mut events = std::mem::take(events.as_array_mut().unwrap());
        events.sort_by_key(|e| e["seq"].as_i64());
        events
    }

    fn events(&self) -> Vec<Value> {
        self.events_for(TASK)
    }

    fn kinds(&self, kind: &str) -> Vec<Value> {
        self.events()
            .into_iter()
            .filter(|e| e["kind"] == kind)
            .map(|e| e["payload"].clone())
            .collect()
    }

    /// Until `count` turns of the task finished; a failed one fails the test.
    fn finished(&self, count: usize) {
        self.finished_task(TASK, count);
    }

    fn finished_task(&self, task: &str, count: usize) {
        let deadline = Instant::now() + WAIT;
        loop {
            let events = self.events_for(task);
            if let Some(failed) = events.iter().find(|e| e["kind"] == "turn.failed") {
                panic!("turn failed: {failed}");
            }
            if events
                .iter()
                .filter(|e| e["kind"] == "turn.finished")
                .count()
                >= count
            {
                return;
            }
            assert!(Instant::now() < deadline, "turn {count} never finished");
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn idle(&self) {
        self.wait_for_state(TASK, "idle");
    }

    fn wait_for_state(&self, task_id: &str, state: &str) -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let snapshot = self.call("subscribe", Value::Null);
            if let Some(task) = snapshot["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .find(|task| task["taskId"] == task_id && task["state"] == state)
            {
                return task.clone();
            }
            assert!(Instant::now() < deadline, "the task never became {state}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Ends by its standard input, as when its window goes away.
    fn end(mut self) {
        self.input.0.lock().unwrap().take();
        let deadline = Instant::now() + WAIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "orcharness-kerneld does not stop"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn repository(dir: &Path) -> PathBuf {
    let repo = dir.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    repo
}

fn turn(consigne: &str) -> Value {
    json!({ "taskId": TASK, "engine": "opencode", "consigne": consigne, "attachments": [],
            "model": null, "effort": null, "fast": null })
}

/// A first turn, the task closed and its daemon gone, then `harness_resume` on a new daemon
/// and its turn. Returns the second daemon, the task's journal still readable there.
/// How the task goes before it is reopened.
#[derive(Clone, Copy)]
struct Flow {
    /// Prepared ahead of its first message (`harness_prepare`, its agent's session opened
    /// then), as a window does.
    prepared: bool,
    /// Its folder restored to the start of the task before it is reopened.
    restored: bool,
}

fn start_close_and_resume(data: &Path, repo: &Path, opencode: &Path, flow: Flow) -> Daemon {
    let first = Daemon::start(data, opencode);
    let placed = json!({ "taskId": TASK, "repo": repo, "engine": "opencode",
                         "placement": "worktree", "permissionMode": "full" });
    if flow.prepared {
        first.call("harness_prepare", placed.clone());
    }
    let mut start = turn("Write hello.txt");
    for (key, value) in placed.as_object().unwrap() {
        start[key] = value.clone();
    }
    start["system"] = Value::Null;
    start["systemDigest"] = Value::Null;
    first.call("harness_start", start);
    first.finished(1);
    first.call("harness_close", json!({ "taskId": TASK }));
    first.end();
    let second = Daemon::start(data, opencode);
    if flow.restored {
        let created = &second.kinds("checkpoint.created")[0];
        let start = created["parent"]
            .as_str()
            .unwrap_or_else(|| panic!("{created}"));
        second.call(
            "harness_restore_checkpoint",
            json!({ "taskId": TASK, "checkpoint": start }),
        );
    }
    second.call("harness_resume", turn("MARKER-NEXT"));
    second.finished(2);
    second
}

/// The session of each `engine.opencode.init`, in order, and whether it was loaded.
fn inits(daemon: &Daemon) -> Vec<(String, bool)> {
    daemon
        .kinds("engine.opencode.init")
        .iter()
        .map(|p| {
            (
                p["sessionId"].as_str().unwrap().to_owned(),
                p["loaded"] == true,
            )
        })
        .collect()
}

/// A data folder where the scripted agent stands for OpenCode (`opencode acp` and its
/// `--version`), logging to `agent.log`. The first turn costs 0.50; after a load OpenCode's
/// total is 0.50, then 1.00. `None` once skipped.
fn scripted(dir: &Path, extra: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
    backend_or_skip()?;
    let Some(python) = orcharness_kernel_python::find_python() else {
        skip("the scripted agent is a Python 3 script, not found here");
        return None;
    };
    let data = dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    // The script lives in this repository, which the engine profile does not read.
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    let log = dir.join("agent.log");
    let program = dir.join("opencode");
    executable_fixture::write(
        &program,
        format!(
            "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo 'opencode v{version}'; exit 0; }}\n\
             exec {python:?} {script:?} FAKE_NAME=OpenCode FAKE_VERSION={version} FAKE_TURN=tool \
             FAKE_LOAD=1 FAKE_COST=0.5 FAKE_LOAD_COST=0.5 FAKE_LOG={log:?} {extra} \"$@\"\n",
            script = concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../engine-acp/tests/fake_acp.py"
            ),
            version = orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION,
        ),
        0o755,
    );
    Some((data, program, log))
}

/// What the scripted agent received for `method`, in order.
fn received(log: &Path, method: &str) -> Vec<Value> {
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .filter(|e| e["received"] == method)
        .map(|e| e["params"].clone())
        .collect()
}

/// Prepared ahead (`harness_prepare` opens the agent's session before the first message),
/// the task journals that session once, and a reopened one loads it.
#[test]
fn a_closed_task_resumes_in_its_scripted_agent_session_through_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "") else {
        return;
    };
    let flow = Flow {
        prepared: true,
        restored: false,
    };
    let daemon = start_close_and_resume(&data, &repository(dir.path()), &program, flow);

    // The first session, loaded back by the second process: never a new one.
    let received = |method: &str| received(&log, method);
    assert_eq!(received("session/new").len(), 1);
    let loaded = received("session/load");
    assert_eq!(loaded.len(), 1, "{loaded:?}");
    assert_eq!(loaded[0]["sessionId"], "S1");
    assert_eq!(
        inits(&daemon),
        [("S1".to_owned(), false), ("S1".to_owned(), true)]
    );
    let resume = &daemon.kinds("engine.opencode.resume")[0];
    assert_eq!(resume["sessionId"], "S1");
    assert_eq!(resume["sessionUsd"], 0.5);
    // No recap with the message: the history is the agent's own.
    let prompts = received("session/prompt");
    let second = prompts[1]["prompt"].to_string();
    assert!(second.contains("MARKER-NEXT"), "{second}");
    assert!(second.contains("This conversation was resumed"), "{second}");
    assert!(!second.contains("Turn 1 request"), "{second}");
    // The journaled 0.50 is where the loaded session counts from: 1.00 charges 0.50.
    let added: Vec<Value> = daemon
        .kinds("budget.usage")
        .iter()
        .map(|u| u["added"]["usd"].clone())
        .collect();
    assert_eq!(added, [json!(0.5), json!(0.5)]);
}

/// A task whose folder was restored to a checkpoint after its last turn is not loaded back:
/// its session holds turns whose files are gone. It starts from the recap, which says the
/// folder went back.
#[test]
fn a_task_restored_to_a_checkpoint_resumes_from_its_recap() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "") else {
        return;
    };
    let flow = Flow {
        prepared: false,
        restored: true,
    };
    let daemon = start_close_and_resume(&data, &repository(dir.path()), &program, flow);
    assert!(received(&log, "session/load").is_empty());
    assert_eq!(received(&log, "session/new").len(), 2);
    assert!(daemon.kinds("engine.opencode.resume").is_empty());
    let second = received(&log, "session/prompt")[1]["prompt"].to_string();
    assert!(
        second.contains("restored the task folder") && second.contains("Write hello.txt"),
        "{second}"
    );
    assert!(
        !second.contains("the conversation above is restored"),
        "{second}"
    );
}

#[test]
fn acp_records_the_session_before_a_prompt_that_kills_the_daemon() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "FAKE_KILL_HOST=1") else {
        return;
    };
    let mut daemon = Daemon::start(&data, &program);
    let mut start = turn("The first request");
    start["repo"] = json!(repository(dir.path()));
    start["placement"] = json!("worktree");
    start["permissionMode"] = json!("full");
    let _admission = daemon.client.call("harness_start", start, CALL_LIMIT);
    let deadline = Instant::now() + WAIT;
    while daemon.child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "the fake did not receive the prompt"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let journal =
        orcharness_kernel_store::journal::Journal::open_query_only(data.join("journal.sqlite3"))
            .unwrap();
    let events = journal.task_events(TASK).unwrap();
    assert_eq!(received(&log, "session/prompt")[0]["sessionId"], "S1");
    assert!(events
        .iter()
        .any(|e| e.kind == "engine.opencode.session" && e.payload["sessionId"] == "S1"));
    assert!(!events.iter().any(|e| e.kind == "turn.finished"));
}

#[test]
fn a_durable_admission_is_replayed_only_if_its_prompt_never_left() {
    const KEYED: &str = "KEYED-REQUEST";
    for (kill_agent, prompt_sent) in [
        ("FAKE_KILL_HOST_ON_MODEL=m2", false),
        ("FAKE_KILL_HOST_ON_PROMPT=KEYED-REQUEST", true),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let Some((data, program, log)) = scripted(
            dir.path(),
            &format!("FAKE_MODELS=1 FAKE_LOAD=0 {kill_agent}"),
        ) else {
            return;
        };
        let mut daemon = Daemon::start(&data, &program);
        let mut start = turn("First request");
        start["repo"] = json!(repository(dir.path()));
        start["placement"] = json!("worktree");
        start["permissionMode"] = json!("full");
        daemon.call("harness_start", start);
        daemon.finished(1);
        daemon.idle();
        let mut send = turn(KEYED);
        send.as_object_mut().unwrap().remove("engine");
        send["idempotencyKey"] = json!("model-change-crash");
        send["model"] = json!("m2");
        send["attachments"] = json!([{
            "name": "evidence.txt",
            "content": "data:text/plain;base64,c3RhZ2Vk"
        }]);
        let _admission = daemon.client.call("harness_send", send, CALL_LIMIT);
        let deadline = Instant::now() + WAIT;
        while daemon.child.try_wait().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "the fake did not kill the daemon"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let keyed_prompts = || {
            // A recap can mention an earlier request. Count the actual user block.
            received(&log, "session/prompt")
                .into_iter()
                .filter(|prompt| {
                    prompt["prompt"]
                        .as_array()
                        .and_then(|blocks| blocks.last())
                        .and_then(|block| block["text"].as_str())
                        .is_some_and(|text| {
                            text.contains("KEYED-REQUEST\n\nFiles attached by the user")
                                && text.ends_with("/evidence.txt")
                        })
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(keyed_prompts().len(), usize::from(prompt_sent));
        let journal = orcharness_kernel_store::journal::Journal::open_query_only(
            data.join("journal.sqlite3"),
        )
        .unwrap();
        let events = journal.task_events(TASK).unwrap();
        assert!(
            !events.iter().any(|e| e.kind == "task.model_selected"),
            "the engine had not answered the turn when the daemon stopped"
        );
        let admission = events
            .iter()
            .find(|e| e.kind == "turn.queued_by_user")
            .unwrap();
        let id = admission.payload["admissionId"].as_str().unwrap();
        assert!(events
            .iter()
            .any(|e| e.kind == "turn.started" && e.payload["admissionId"] == id));
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "turn.admission_dispatched" && e.payload["admissionId"] == id)
                .count(),
            usize::from(prompt_sent)
        );
        let staged = data
            .join("runtime-context")
            .join(TASK)
            .join("queued-turns")
            .join(id);
        assert!(
            staged.exists(),
            "a dead daemon cannot have released the bytes"
        );
        drop(journal);
        drop(daemon);

        scripted(dir.path(), "FAKE_MODELS=1 FAKE_LOAD=0").unwrap();
        let reopened = Daemon::start(&data, &program);
        reopened.call("harness_resume", turn("After the daemon crash"));
        reopened.finished(2);
        assert_eq!(
            keyed_prompts().len(),
            1,
            "{kill_agent}: {:?}",
            reopened
                .kinds("turn.started")
                .iter()
                .map(|event| (
                    &event["consigne"],
                    &event["editorPrompt"],
                    &event["admissionPending"],
                ))
                .collect::<Vec<_>>(),
        );
        assert!(keyed_prompts()[0]["prompt"]
            .to_string()
            .contains("evidence.txt"));
        if !prompt_sent {
            assert_eq!(
                keyed_prompts()[0]["prompt"]
                    .to_string()
                    .matches(KEYED)
                    .count(),
                1
            );
            reopened.finished(3);
        }
        assert_eq!(
            reopened.kinds("turn.admission_dispatched"),
            [json!({"admissionId": id})]
        );
        assert_eq!(
            reopened.kinds("task.model_selected").len(),
            usize::from(!prompt_sent)
        );
        reopened.idle();
        assert!(
            !staged.exists(),
            "a consumed admission keeps no staged bytes"
        );
    }
}

#[test]
fn closing_a_secret_bearing_opencode_session_erases_its_database_pages() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, acp, _)) = scripted(dir.path(), "FAKE_SESSION_ID=ses_remove") else {
        return;
    };
    let python = orcharness_kernel_python::find_python().unwrap();
    let program = dir.path().join("opencode-with-sqlite");
    let commands = dir.path().join("sqlite_commands.py");
    std::fs::write(
        &commands,
        r#"
import os
import pathlib
import sqlite3
import sys

database = pathlib.Path(os.environ["XDG_DATA_HOME"]) / "opencode" / "opencode.db"
if sys.argv[1:] == ["debug", "paths", "db"]:
    print(database)
else:
    with sqlite3.connect(database) as db:
        db.execute("PRAGMA secure_delete=OFF")
        db.execute("PRAGMA foreign_keys=ON")
        if sys.argv[1:] == ["session", "delete", "ses_remove", "--standalone"]:
            db.execute("DELETE FROM session_v2 WHERE id = ?", ("ses_remove",))
        elif sys.argv[1:] == ["session", "list", "--standalone"]:
            print(" ".join(row[0] for row in db.execute("SELECT id FROM session_v2")))
        else:
            sys.exit(1)
"#,
    )
    .unwrap();
    executable_fixture::write(
        &program,
        format!("#!/bin/sh\ncase \"$1\" in\n  debug|session) exec {python:?} {commands:?} \"$@\" ;;\n  *) exec {acp:?} \"$@\" ;;\nesac\n"),
        0o755,
    );
    let xdg = data.join("acp/opencode/xdg/data");
    let database = xdg.join("opencode/opencode.db");
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let db = rusqlite::Connection::open(&database).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         PRAGMA secure_delete=OFF;
         CREATE TABLE session_v2(id TEXT PRIMARY KEY);
         CREATE TABLE session_message(
            session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
            content TEXT NOT NULL
         );
         INSERT INTO session_v2 VALUES ('ses_remove'), ('ses_keep');",
    )
    .unwrap();
    let secret = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    db.execute(
        "INSERT INTO session_message VALUES ('ses_remove', ?1)",
        [secret],
    )
    .unwrap();
    db.execute_batch("PRAGMA wal_checkpoint(PASSIVE)").unwrap();
    let has_secret = |file: &Path| {
        std::fs::read(file)
            .unwrap_or_default()
            .windows(secret.len())
            .any(|bytes| bytes == secret.as_bytes())
    };
    assert!(has_secret(&database));
    assert!(has_secret(&database.with_extension("db-wal")));

    let daemon = Daemon::start(&data, &program);
    let mut start = turn(&format!("Read this value: {secret}"));
    start["repo"] = json!(repository(dir.path()));
    start["placement"] = json!("worktree");
    start["permissionMode"] = json!("full");
    daemon.call("harness_start", start);
    daemon.finished(1);
    assert_eq!(daemon.kinds("turn.started")[0]["secretInMessage"], true);
    assert_eq!(
        daemon.kinds("engine.opencode.session")[0]["sessionId"],
        "ses_remove"
    );
    daemon.call("harness_close", json!({ "taskId": TASK }));
    let deadline = Instant::now() + WAIT;
    while has_secret(&database) || has_secret(&database.with_extension("db-wal")) {
        assert!(
            Instant::now() < deadline,
            "the closed session's value still exists on disk"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let listed = Command::new(&program)
        .args(["session", "list", "--standalone"])
        .env_clear()
        .env("XDG_DATA_HOME", &xdg)
        .output()
        .unwrap();
    assert!(listed.status.success());
    assert_eq!(String::from_utf8_lossy(&listed.stdout).trim(), "ses_keep");
    assert!(!has_secret(&database.with_extension("db-shm")));
}

/// A checkpoint restored while the task is open ends the agent's session: the next turn
/// opens a new one with the recap, and the session from before the restore is never loaded
/// back, even when the agent names the new one as it did the old (`S1`, the scripted agent).
#[test]
fn a_hot_restore_ends_the_agent_session() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "") else {
        return;
    };
    let repo = repository(dir.path());
    let first = Daemon::start(&data, &program);
    let mut start = turn("Write hello.txt");
    for (key, value) in [
        ("repo", json!(repo)),
        ("engine", json!("opencode")),
        ("placement", json!("worktree")),
        ("permissionMode", json!("full")),
        ("system", Value::Null),
        ("systemDigest", Value::Null),
    ] {
        start[key] = value;
    }
    first.call("harness_start", start);
    first.finished(1);
    let checkpoint = first.kinds("checkpoint.created")[0]["commit"]
        .as_str()
        .unwrap()
        .to_owned();
    first.call(
        "harness_restore_checkpoint",
        json!({ "taskId": TASK, "checkpoint": checkpoint }),
    );
    first.call(
        "harness_send",
        json!({ "taskId": TASK, "consigne": "After the restore", "attachments": [],
                "model": null, "effort": null, "fast": null }),
    );
    first.finished(2);
    assert_eq!(received(&log, "session/new").len(), 2);
    let second = received(&log, "session/prompt")[1]["prompt"].to_string();
    assert!(
        second.contains("restored to a checkpoint or rebased"),
        "{second}"
    );
    first.call("harness_close", json!({ "taskId": TASK }));
    first.end();
    let reopened = Daemon::start(&data, &program);
    reopened.call("harness_resume", turn("MARKER-NEXT"));
    reopened.finished(3);
    assert!(received(&log, "session/load").is_empty());
    assert_eq!(received(&log, "session/new").len(), 3);
}

#[test]
fn a_refusal_after_restore_cannot_make_an_older_session_resumable() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "FAKE_MODELS=1 FAKE_REFUSE_MODEL=m2")
    else {
        return;
    };
    let first = Daemon::start(&data, &program);
    let mut start = turn("Before the restore");
    start["repo"] = json!(repository(dir.path()));
    start["placement"] = json!("worktree");
    start["permissionMode"] = json!("full");
    first.call("harness_start", start);
    first.finished(1);
    first.idle();
    let checkpoint = first.kinds("checkpoint.created")[0]["commit"].clone();
    first.call(
        "harness_restore_checkpoint",
        json!({"taskId": TASK, "checkpoint": checkpoint}),
    );
    first.call(
        "harness_send",
        json!({"taskId": TASK, "consigne": "On a removed model", "model": "m2",
               "attachments": []}),
    );
    ended(&first, 2);
    first.idle();
    let failure = &first.kinds("turn.failed")[0]["error"];
    assert!(failure.as_str().unwrap().contains("model not available"));
    let opened = received(&log, "session/new");
    assert_eq!(opened.len(), 2);
    assert_eq!(received(&log, "session/prompt").len(), 1);
    first.call("harness_close", json!({"taskId": TASK}));
    first.end();

    // Both earlier sessions used S1, including the fresh session that refused m2.
    // A repeat of the old identifier after a restore must not make it loadable.
    let reopened = Daemon::start(&data, &program);
    reopened.call("harness_resume", turn("After reopening"));
    ended(&reopened, 3);
    assert_eq!(reopened.kinds("turn.finished").len(), 2);
    assert!(received(&log, "session/load").is_empty());
    assert_eq!(received(&log, "session/new").len(), 3);
    let prompts = received(&log, "session/prompt");
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1]["prompt"].to_string().contains("After reopening"));
}

/// Until `count` turns of the task ended, finished or failed.
fn ended(daemon: &Daemon, count: usize) {
    let deadline = Instant::now() + WAIT;
    while daemon
        .events()
        .iter()
        .filter(|e| e["kind"] == "turn.finished" || e["kind"] == "turn.failed")
        .count()
        < count
    {
        assert!(Instant::now() < deadline, "turn {count} never finished");
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// A session opened ahead whose first turn fails (its model refused) is still the task's:
/// journaled when it was opened, not by a turn that succeeds, so the next turn and the
/// reopened task go on in it.
#[test]
fn a_prepared_session_whose_first_turn_fails_is_loaded_back() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "FAKE_MODELS=1 FAKE_REFUSE_MODEL=m2")
    else {
        return;
    };
    let repo = repository(dir.path());
    let first = Daemon::start(&data, &program);
    let placed = json!({ "taskId": TASK, "repo": repo, "engine": "opencode",
                         "placement": "worktree", "permissionMode": "full" });
    first.call("harness_prepare", placed.clone());
    let mut start = turn("Write hello.txt");
    for (key, value) in placed.as_object().unwrap() {
        start[key] = value.clone();
    }
    start["model"] = json!("m2");
    start["system"] = Value::Null;
    start["systemDigest"] = Value::Null;
    first.call("harness_start", start);
    ended(&first, 1);
    assert_eq!(
        first.kinds("turn.failed").len(),
        1,
        "{:?}",
        first.kinds("turn.failed")
    );
    first.call(
        "harness_send",
        json!({ "taskId": TASK, "consigne": "Once more", "attachments": [],
                "model": "m1", "effort": null, "fast": null }),
    );
    ended(&first, 2);
    assert_eq!(first.kinds("turn.finished").len(), 1);
    let sessions = first.kinds("engine.opencode.session");
    assert_eq!(sessions, [json!({ "sessionId": "S1" })]);
    first.call("harness_close", json!({ "taskId": TASK }));
    first.end();
    let second = Daemon::start(&data, &program);
    second.call("harness_resume", turn("MARKER-NEXT"));
    ended(&second, 3);
    let loaded = received(&log, "session/load");
    assert_eq!(loaded.len(), 1, "{loaded:?}");
    assert_eq!(loaded[0]["sessionId"], "S1");
    assert_eq!(received(&log, "session/new").len(), 1);
}

/// One load per process: the host's `session/load` fails (the agent lost the session for
/// a moment), and the runtime loop does not try it again, which would count the loaded
/// session's whole cost as this turn's. It rebuilds the context in a new session.
#[test]
fn a_failed_host_load_is_not_tried_again_by_the_runtime_loop() {
    let dir = tempfile::tempdir().unwrap();
    let Some((data, program, log)) = scripted(dir.path(), "FAKE_LOAD_FAIL_ONCE=1") else {
        return;
    };
    write_file(&data, Flag::RuntimeContext, Some(true)).unwrap();
    let flow = Flow {
        prepared: false,
        restored: false,
    };
    let daemon = start_close_and_resume(&data, &repository(dir.path()), &program, flow);
    assert_eq!(received(&log, "session/load").len(), 1);
    assert_eq!(received(&log, "session/new").len(), 2);
    assert_eq!(daemon.kinds("runtime.resume_refused").len(), 1);
    assert_eq!(daemon.kinds("runtime.reconstructed").len(), 1);
    // The new session's own cost, 0.50, never the loaded one's 1.00.
    let added: Vec<Value> = daemon
        .kinds("budget.usage")
        .iter()
        .map(|u| u["added"]["usd"].clone())
        .collect();
    assert_eq!(added, [json!(0.5), json!(0.5)]);
    let second = received(&log, "session/prompt")[1]["prompt"].to_string();
    assert!(second.contains("Conversation checkpoint"), "{second}");
}

/// A fake provider of the OpenAI chat API on 127.0.0.1: with `kernel_run_code` offered, the
/// model calls it once, then repeats its result; it keeps every request.
fn provider() -> (u16, Arc<Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let kept = Arc::clone(&kept);
            std::thread::spawn(move || serve(stream, &kept));
        }
    });
    (port, requests)
}

fn serve(mut stream: TcpStream, requests: &Mutex<Vec<Value>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let (mut start, mut length) = (String::new(), 0);
    if reader.read_line(&mut start).is_err() {
        return;
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    if !start.contains(" /v1/chat/completions ") {
        let _ = write!(
            stream,
            "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n"
        );
        return;
    }
    requests.lock().unwrap().push(request.clone());
    let tools: Vec<&str> = request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    let last = request["messages"].as_array().and_then(|m| m.last());
    let usage = json!({ "choices": [], "usage": { "prompt_tokens": 120, "completion_tokens": 8, "total_tokens": 128 } });
    let chunks = if last.is_some_and(|m| m["role"] == "tool") {
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "content": "Done" }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
            usage,
        ]
    } else if tools.contains(&"kernel_run_code") {
        let code = json!({ "code": "print(6 * 7)" }).to_string();
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function",
                  "function": { "name": "kernel_run_code", "arguments": code } },
            ] }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            usage,
        ]
    } else {
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "content": "Title" }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
            usage,
        ]
    };
    let mut reply: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    reply.push_str("data: [DONE]\n\n");
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn configure_local_provider(data: &Path) -> (u16, Arc<Mutex<Vec<Value>>>) {
    let (port, requests) = provider();
    let folder = data.join("acp/opencode/xdg/config/opencode");
    std::fs::create_dir_all(&folder).unwrap();
    let configuration = json!({
        "model": "t/m",
        "providers": { "t": {
            "name": "Test", "package": "aisdk:@ai-sdk/openai-compatible",
            "settings": { "apiKey": "test", "baseURL": format!("http://127.0.0.1:{port}/v1") },
            "models": { "m": {
                "name": "M", "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
                "cost": { "input": 0, "output": 0 }, "limit": { "context": 100000, "output": 10000 },
            } },
        } },
    });
    std::fs::write(folder.join("opencode.json"), configuration.to_string()).unwrap();
    (port, requests)
}

/// The real OpenCode, under the engine sandbox (on by default), its provider the fake one
/// declared in its own configuration: the second daemon loads its session, and the model
/// gets the first turn with the new message.
#[test]
fn a_closed_task_resumes_in_its_opencode_session_through_the_daemon() {
    if backend_or_skip().is_none() {
        return;
    }
    let validated = orcharness_kernel_engine_acp::opencode::OPENCODE_VERSION;
    let Some(program) = std::env::var_os("ORCHARNESS_KERNEL_OPENCODE").map(PathBuf::from) else {
        skip(format_args!(
            "OpenCode {validated} not given: ORCHARNESS_KERNEL_OPENCODE"
        ));
        return;
    };
    let version = Command::new(&program)
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default();
    if version
        .trim_start_matches("opencode ")
        .trim_start_matches('v')
        != validated
    {
        skip(format_args!(
            "OpenCode {version:?} found ({program:?}), contract asked for {validated}"
        ));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    let (_, requests) = configure_local_provider(&data);
    let flow = Flow {
        prepared: false,
        restored: false,
    };
    let daemon = start_close_and_resume(&data, &repository(dir.path()), &program, flow);

    let inits = inits(&daemon);
    assert_eq!(inits.len(), 2, "{inits:?}");
    assert_eq!(inits[1], (inits[0].0.clone(), true));
    assert_eq!(
        daemon.kinds("engine.opencode.resume")[0]["sessionId"],
        json!(inits[0].0)
    );
    assert!(daemon
        .kinds("engine.opencode.isolation")
        .iter()
        .all(|p| p["isolation"] == "kernel"));
    let requests = requests.lock().unwrap();
    let expected = [
        "kernel_delegate",
        "kernel_read_text",
        "kernel_run_code",
        "read",
    ];
    let offered = |request: &Value| {
        let mut tools: Vec<String> = request["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
            .collect();
        tools.sort_unstable();
        tools
    };
    // Keep the kernel-backed read and the other kernel tools after a daemon restart.
    for request in requests.iter().filter(|r| r["tools"].is_array()) {
        let tools = offered(request);
        assert!(tools.is_empty() || tools == expected, "{tools:?}");
    }
    // The resumed request still offers them: the loaded session kept its MCP server.
    let resumed: Vec<&Value> = requests
        .iter()
        .filter(|r| r.to_string().contains("MARKER-NEXT"))
        .collect();
    assert!(!resumed.is_empty(), "the resumed turn reaches the model");
    assert_eq!(offered(resumed[0]), expected);
    let last = resumed.last().unwrap().to_string();
    assert!(last.contains("Write hello.txt"), "{last}");
    assert!(!last.contains("Turn 1 request"), "{last}");
}

/// Run the real CLI against its own SQLite schema and the same loopback provider as the
/// resume test. Deletion commands are standalone even on hosts without engine loopback.
#[test]
fn closing_a_secret_bearing_session_erases_it_from_real_opencode() {
    use orcharness_kernel_engine_acp::opencode::{self, OPENCODE_VERSION};
    use orcharness_kernel_platform::{shell_path::NO_LOGIN_SHELL, terminal::shell_quote};
    use std::os::unix::process::ExitStatusExt;

    if backend_or_skip().is_none() {
        return;
    }
    let Some(program) = std::env::var_os("ORCHARNESS_KERNEL_OPENCODE").map(PathBuf::from) else {
        skip(format_args!(
            "OpenCode {OPENCODE_VERSION} not given: ORCHARNESS_KERNEL_OPENCODE"
        ));
        return;
    };
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path().canonicalize().unwrap();
    let data = root.join("data");
    let profile = data.join("acp/opencode");
    let project = root.join("project");
    let home = root.join("daemon-home");
    for folder in [&profile, &project, &home] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let catalog = profile.join("fixture-models.json");
    std::fs::write(&catalog, "{}").unwrap();
    let wrapper = root.join("opencode");
    let pause_delete = root.join("pause-delete");
    let delete_entered = root.join("delete-entered");
    let paused = shell_quote(pause_delete.to_str().unwrap());
    let entered = shell_quote(delete_entered.to_str().unwrap());
    executable_fixture::write(
        &wrapper,
        format!(
            r#"#!/bin/sh
export OPENCODE_DISABLE_MODELS_FETCH=1 OPENCODE_MODELS_PATH={}
if [ "$1" = session ] && [ "$2" = delete ] && [ -f {paused} ]; then
    : > {entered}
    while [ -f {paused} ] && kill -0 "$PPID" 2>/dev/null; do sleep 0.02; done
    exit 1
fi
exec {} "$@"
"#,
            shell_quote(catalog.to_str().unwrap()),
            shell_quote(program.to_str().unwrap())
        ),
        0o700,
    );
    let (port, requests) = configure_local_provider(&data);
    let proxy = format!("http://127.0.0.1:{port}");
    let isolated = |binary: &Path| {
        let mut command = Command::new(binary);
        command
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env(NO_LOGIN_SHELL, "1")
            // The fake listener also rejects any proxy request for an external host.
            .env("HTTPS_PROXY", &proxy)
            .env("HTTP_PROXY", &proxy)
            .env("NO_PROXY", "127.0.0.1,localhost")
            .current_dir(&project);
        command
    };
    let side = |args: &[&str]| {
        isolated(&wrapper)
            .envs(opencode::env(&profile).unwrap())
            .args(args)
            .output()
            .unwrap()
    };
    let version = side(&["--version"]);
    assert!(
        version.status.success(),
        "OpenCode --version: {}",
        version.status
    );
    let printed = String::from_utf8_lossy(&version.stdout);
    if printed
        .split_whitespace()
        .last()
        .map(|v| v.trim_start_matches('v'))
        != Some(OPENCODE_VERSION)
    {
        skip(format_args!(
            "OpenCode {printed:?} found, contract asked for {OPENCODE_VERSION}"
        ));
        return;
    }
    // This test checks the database contract. The other native test checks the
    // engine profile, which cannot supply loopback on every test host.
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    let daemon = || Daemon::spawn(isolated(Path::new(ORCHARNESS_KERNELD)), &data, &wrapper);
    let start = |daemon: &Daemon, task: &str, prompt: &str| {
        let mut request = turn(prompt);
        request["taskId"] = json!(task);
        request["repo"] = json!(&project);
        request["placement"] = json!("folder");
        request["permissionMode"] = json!("full");
        daemon.call("harness_start", request);
        daemon.finished_task(task, 1);
        daemon
            .events_for(task)
            .into_iter()
            .find(|event| event["kind"] == "engine.opencode.session")
            .unwrap()["payload"]["sessionId"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let close = |daemon: Daemon, task: &str| {
        daemon.call("harness_close", json!({"taskId": task}));
        // The reply only acknowledges the close request. EOF would kill the
        // daemon before its task thread finishes deleting the session.
        let view = daemon.wait_for_state(task, "closed");
        assert!(
            view["error"].is_null(),
            "task close failed: {}",
            view["error"]
        );
        daemon.end();
    };
    let list = || {
        let output = side(&["session", "list", "--format", "json", "--standalone"]);
        assert!(
            output.status.success(),
            "OpenCode could not list its sessions"
        );
        serde_json::from_slice::<Vec<Value>>(&output.stdout)
            .unwrap()
            .into_iter()
            .map(|session| session["id"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    let database = profile.join("xdg/data/opencode/opencode.db");
    const MARKER: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let contains_secret = || {
        ["db", "db-wal", "db-shm", "db-journal"]
            .into_iter()
            .any(|ext| match std::fs::read(database.with_extension(ext)) {
                Ok(bytes) => bytes
                    .windows(MARKER.len())
                    .any(|window| window == MARKER.as_bytes()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                Err(error) => panic!("read OpenCode database file {ext}: {error}"),
            })
    };

    const KEEP: &str = "desk-opencode-keep";
    let keep_daemon = daemon();
    let keep = start(&keep_daemon, KEEP, "MARKER-KEEP");
    close(keep_daemon, KEEP);

    let secret_daemon = daemon();
    let remove = start(&secret_daemon, TASK, &format!("Synthetic marker: {MARKER}"));
    assert_eq!(
        secret_daemon.kinds("turn.started")[0]["secretInMessage"],
        true
    );
    assert_ne!(keep, remove);
    let before = list();
    assert!(before.contains(&keep) && before.contains(&remove));
    assert!(
        contains_secret(),
        "the test value never reached OpenCode's database"
    );

    close(secret_daemon, TASK);
    assert!(database.is_file());
    assert!(
        !contains_secret(),
        "the closed session's value still exists on disk"
    );
    assert_eq!(list().as_slice(), std::slice::from_ref(&keep));

    let kept_daemon = daemon();
    let mut resume = turn("MARKER-RESUMED");
    resume["taskId"] = json!(KEEP);
    kept_daemon.call("harness_resume", resume);
    kept_daemon.finished_task(KEEP, 2);
    let restored = kept_daemon.events_for(KEEP);
    assert!(restored.iter().any(|event| {
        event["kind"] == "engine.opencode.resume" && event["payload"]["sessionId"] == keep
    }));
    assert!(restored.iter().any(|event| {
        event["kind"] == "engine.opencode.init"
            && event["payload"]["sessionId"] == keep
            && event["payload"]["loaded"] == true
    }));
    let saw_old_message = requests.lock().unwrap().iter().any(|request| {
        let messages = request["messages"].to_string();
        messages.contains("MARKER-KEEP") && messages.contains("MARKER-RESUMED")
    });
    assert!(saw_old_message, "the kept transcript was not read back");
    close(kept_daemon, KEEP);

    // Interrupt a later close after acknowledgement and before the delete
    // command starts. The original task must retry deletion when reopened.
    const INTERRUPTED: &str = "desk-opencode-interrupted-close";
    let mut interrupted = daemon();
    let remaining = start(
        &interrupted,
        INTERRUPTED,
        &format!("Interrupted marker: {MARKER}"),
    );
    std::fs::write(&pause_delete, "").unwrap();
    interrupted.call("harness_close", json!({"taskId": INTERRUPTED}));
    let deadline = Instant::now() + WAIT;
    while !delete_entered.is_file() {
        assert!(
            Instant::now() < deadline,
            "the close never reached OpenCode deletion"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    interrupted.child.kill().unwrap();
    assert_eq!(
        interrupted.child.wait().unwrap().signal(),
        Some(libc::SIGKILL)
    );
    std::fs::remove_file(pause_delete).unwrap();
    assert!(list().contains(&remaining));
    assert!(contains_secret());

    let recovered = daemon();
    let mut resume = turn("MARKER-RECOVERED");
    resume["taskId"] = json!(INTERRUPTED);
    recovered.call("harness_resume", resume);
    recovered.finished_task(INTERRUPTED, 2);
    assert!(
        !contains_secret(),
        "reopening left the interrupted deletion pending"
    );
    let listed = list();
    assert!(!listed.contains(&remaining) && listed.contains(&keep));
    assert!(!recovered.events_for(INTERRUPTED).iter().any(|event| {
        event["kind"] == "engine.opencode.resume" && event["payload"]["sessionId"] == remaining
    }));
    close(recovered, INTERRUPTED);
    assert_eq!(list(), [keep]);
}
