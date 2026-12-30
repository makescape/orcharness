//! A keyed `harness_start` across a daemon killed at once (SIGKILL), as a machine that
//! stops: before the first turn the key says `interrupted` and starts nothing more; once the
//! turn started it is answered as before, and the message never leaves twice. The scripted
//! Codex (`daemon_codex.py`) stands in for the real one, so no model runs.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const KEY: &str = "night/20261225T0230";
const TASK: &str = "desk-scheduled-1";

struct Setup {
    dir: tempfile::TempDir,
    data: PathBuf,
    folder: PathBuf,
    codex: PathBuf,
}

impl Setup {
    /// Its Codex does not answer while `hold_start` exists, nor ends a turn before
    /// `release` does.
    fn new() -> Option<Self> {
        backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            skip("the fake engine is a Python 3 script, not found here");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (data, folder) = (root.join("data"), root.join("folder"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&folder).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        // The scripts live in this repository, which the engine profile does not read.
        write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
        let codex = root.join("codex");
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" != --version ]; then\n\
             while [ -f '{root}/hold_start' ]; do sleep 0.05; done\n\
             fi\n\
             exec '{python}' '{FAKE_CODEX}' FAKE_VERSION={version} FAKE_TURN=wait \
             'FAKE_RELEASE={root}/release' 'FAKE_LOG={root}/codex.log' \"$@\"\n",
            root = root.display(),
            python = python.display(),
            version = orcharness_kernel_engine_codex::CODEX_VERSION,
        );
        std::fs::write(&codex, script).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        Some(Self {
            data,
            folder,
            codex,
            dir,
        })
    }

    fn start(&self) -> Value {
        json!({
            "taskId": TASK, "repo": self.folder, "engine": "codex", "placement": "folder",
            "permissionMode": "auto", "system": null, "systemDigest": null,
            "consigne": "Check the night build", "attachments": [], "model": null,
            "effort": null, "fast": null, "idempotencyKey": KEY,
        })
    }

    /// The turns Codex was asked for, by every daemon.
    fn turns_asked(&self) -> usize {
        std::fs::read_to_string(self.dir.path().join("codex.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["received"]["method"] == "turn/start")
            .count()
    }

    fn until_turns(&self, count: usize) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while self.turns_asked() < count {
            assert!(Instant::now() < deadline, "turn {count} never left");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

struct Daemon {
    child: Child,
    client: Arc<Client>,
}

impl Drop for Daemon {
    /// SIGKILL: nothing of the daemon runs any more, nor gets to clean up.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    fn open(setup: &Setup) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-kerneld"))
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(&setup.data)
            .env("ORCHARNESS_KERNEL_CODEX", &setup.codex)
            .env(orcharness_kernel_host::model_catalog::REFRESH_ENV, "off")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let client = Arc::new(Client::new(child.stdin.take().unwrap(), local::PEER));
        let output = child.stdout.take().unwrap();
        let reader = Arc::clone(&client);
        std::thread::spawn(move || reader.read(output, |_| {}));
        Self { child, client }
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    fn admission(&self) -> Value {
        self.call("harness_start_admission", json!({ "idempotencyKey": KEY }))
            .unwrap()
    }

    fn count(&self, kind: &str) -> usize {
        let events = self
            .call("harness_journal", json!({ "limit": 1000, "taskId": TASK }))
            .unwrap();
        let events = events.as_array().unwrap();
        events.iter().filter(|event| event["kind"] == kind).count()
    }

    fn until(&self, kind: &str) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while self.count(kind) == 0 {
            assert!(Instant::now() < deadline, "no {kind}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn a_daemon_killed_before_the_first_turn_leaves_an_interrupted_key() {
    let Some(setup) = Setup::new() else { return };
    let hold = setup.dir.path().join("hold_start");
    std::fs::write(&hold, "").unwrap();
    let daemon = Daemon::open(&setup);
    assert_eq!(daemon.admission()["admitted"], false);
    let first = daemon.call("harness_start", setup.start()).unwrap();
    assert_eq!(first["state"], "starting");
    daemon.until("task.created");
    let starting = daemon.admission();
    assert_eq!(
        (&starting["state"], &starting["turnStarted"]),
        (&json!("starting"), &json!(false))
    );
    drop(daemon);
    std::fs::remove_file(hold).unwrap();

    let daemon = Daemon::open(&setup);
    let cut = daemon.admission();
    assert_eq!(
        (
            &cut["admitted"],
            &cut["taskId"],
            &cut["state"],
            &cut["turnStarted"]
        ),
        (
            &json!(true),
            &json!(TASK),
            &json!("interrupted"),
            &json!(false)
        )
    );
    assert_eq!(cut["admittedAtMs"], starting["admittedAtMs"]);
    let refused = daemon.call("harness_start", setup.start()).unwrap_err();
    assert!(refused.contains("nothing was sent"), "{refused}");
    assert_eq!(daemon.count("turn.started"), 0);
    assert_eq!(setup.turns_asked(), 0);
}

#[test]
fn a_daemon_killed_during_the_first_turn_never_sends_its_message_again() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::open(&setup);
    let first = daemon.call("harness_start", setup.start()).unwrap();
    daemon.until("turn.started");
    setup.until_turns(1);
    drop(daemon);

    let daemon = Daemon::open(&setup);
    assert_eq!(
        daemon.call("harness_start", setup.start()).unwrap(),
        first,
        "the answer of the first request"
    );
    let known = daemon.admission();
    assert_eq!(
        (&known["state"], &known["turnStarted"], &known["taskId"]),
        (&json!("started"), &json!(true), &json!(TASK))
    );
    let mut other = setup.start();
    other["consigne"] = json!("Something else");
    let refused = daemon.call("harness_start", other).unwrap_err();
    assert!(
        refused.contains("already used for another request"),
        "{refused}"
    );
    assert_eq!(daemon.count("task.created"), 1);
    assert_eq!(daemon.count("turn.started"), 1);
    assert_eq!(setup.turns_asked(), 1);
}

/// Without `offline` in the answer, the client stops the session: a lost answer must not cost it.
#[test]
fn an_offline_start_says_so_each_time_its_key_is_sent() {
    let Some(setup) = Setup::new() else { return };
    let mut start = setup.start();
    start["permissionMode"] = json!("plan");
    start["offline"] = json!(true);
    let daemon = Daemon::open(&setup);
    let status = daemon.call("harness_status", json!({})).unwrap();
    if status["offlineSessionProtocol"] != 1 {
        return skip("this machine cannot cut the network of a session");
    }
    let first = daemon.call("harness_start", start.clone()).unwrap();
    assert_eq!(first["offline"], true);
    setup.until_turns(1);
    assert_eq!(
        daemon.call("harness_start", start.clone()).unwrap(),
        first,
        "the answer of the first request"
    );
    drop(daemon);
    let daemon = Daemon::open(&setup);
    assert_eq!(daemon.call("harness_start", start).unwrap(), first);
    assert_eq!(setup.turns_asked(), 1);
}

#[test]
fn a_bounded_start_never_replays_after_the_daemon_dies_before_or_during_its_first_turn() {
    for during in [false, true] {
        let Some(setup) = Setup::new() else { return };
        write_file(&setup.data, Flag::RuntimeGoal, Some(true)).unwrap();
        let mut start = setup.start();
        start["consigne"] = json!("");
        start["goal"] = json!({
            "objective": "Check the night build", "checks": ["true"],
            "limits": { "continuations": 2, "seconds": 900, "tokens": 3000 }
        });
        let hold = setup.dir.path().join("hold_start");
        if !during {
            std::fs::write(&hold, "").unwrap();
        }
        let daemon = Daemon::open(&setup);
        let first = daemon.call("harness_start", start.clone()).unwrap();
        daemon.until("task.created");
        if during {
            setup.until_turns(1);
        }
        drop(daemon);
        if !during {
            std::fs::remove_file(hold).unwrap();
        }

        let daemon = Daemon::open(&setup);
        let known = daemon.admission();
        assert_eq!(known["taskId"], TASK);
        assert_eq!(known["turnStarted"], during);
        let retry = daemon.call("harness_start", start.clone());
        if !during {
            assert_eq!(known["state"], "interrupted");
            assert!(retry.unwrap_err().contains("nothing was sent"));
            assert_eq!(daemon.count("goal.created"), 0);
            assert_eq!(daemon.count("turn.started"), 0);
            assert_eq!(setup.turns_asked(), 0);
            continue;
        }
        assert_eq!(known["state"], "started");
        assert_eq!(retry.unwrap(), first);
        let goal = daemon
            .call("harness_goal_get", json!({ "taskId": TASK }))
            .unwrap();
        assert_eq!(goal["status"], "paused");
        assert_eq!(goal["continuations"], 1);
        assert_eq!(goal["limits"], start["goal"]["limits"]);
        assert_eq!(goal["checks"], start["goal"]["checks"]);
        assert_eq!(daemon.count("turn.started"), 1);
        assert_eq!(setup.turns_asked(), 1);

        // Only a new instruction may consume the second work turn, and only once.
        let resume = json!({ "taskId": TASK, "action": "resume", "idempotencyKey": "resume-once" });
        daemon.call("harness_goal_control", resume.clone()).unwrap();
        setup.until_turns(2);
        daemon.call("harness_goal_control", resume).unwrap();
        assert_eq!(daemon.call("harness_start", start).unwrap(), first);
        assert_eq!(daemon.count("goal.created"), 1);
        assert_eq!(daemon.count("turn.started"), 2);
        assert_eq!(setup.turns_asked(), 2);
    }
}
