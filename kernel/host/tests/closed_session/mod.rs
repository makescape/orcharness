//! A daemon killed at once (SIGKILL) or closed in order, and the session it leaves, for the
//! tests of what a client asks of a closed session. The scripted Codex (`daemon_codex.py`)
//! stands in for the real one, so no model runs.
#![allow(dead_code)]
use orcharness_kernel_core::flags::{write_file, Flag};
use orcharness_kernel_host::daemon::client::{Client, CALL_LIMIT};
use orcharness_kernel_host::daemon::local;
use orcharness_kernel_sandbox::testing::{backend_or_skip, skip};
use serde_json::{json, Value};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const FAKE_CODEX: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
pub const TASK: &str = "desk-goal-1";

pub struct Setup {
    pub dir: tempfile::TempDir,
    pub data: PathBuf,
    pub project: PathBuf,
}

impl Setup {
    /// Its Codex does not answer while `hold_start` exists, exits at once while `broken`
    /// does, and ends no turn before `release` exists. With `plan` it proposes a plan when asked
    /// to, with `ask` it asks a question, with `protected` its cell writes a protected file.
    pub fn new() -> Option<Self> {
        backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            skip("the fake engine is a Python 3 script, not found here");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let (data, project) = (root.join("data"), root.join("project"));
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::fs::write(project.join("notes.txt"), "one\n").unwrap();
        std::fs::write(project.join(".env"), "MODE=0\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["add", "."],
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "one",
            ],
        ] {
            let git = Command::new("git")
                .arg("-C")
                .arg(&project)
                .args(args)
                .status();
            assert!(git.unwrap().success());
        }
        write_file(&data, Flag::RuntimeGoal, Some(true)).unwrap();
        write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
        // The scripts live in this repository, which the engine profile does not read.
        write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
        let script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" != --version ]; then\n\
             [ -f '{root}/broken' ] && exit 3\n\
             while [ -f '{root}/hold_start' ]; do sleep 0.05; done\n\
             fi\n\
             exec '{python}' '{FAKE_CODEX}' FAKE_VERSION={version} FAKE_TURN=wait \
             FAKE_CONFIGURED_MODEL=gpt-test FAKE_CONFIGURED_EFFORT=low \
             'FAKE_PLAN_CASE={root}/plan' 'FAKE_ASK_CASE={root}/ask' \
             'FAKE_PROTECTED_CASE={root}/protected' \
             'FAKE_RELEASE={root}/release' 'FAKE_LOG={root}/codex.log' \"$@\"\n",
            root = root.display(),
            python = python.display(),
            version = orcharness_kernel_engine_codex::CODEX_VERSION,
        );
        let codex = root.join("codex");
        std::fs::write(&codex, script).unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        Some(Self { data, project, dir })
    }

    /// Creates or removes one of the files that drive the scripted Codex.
    pub fn mark(&self, name: &str, on: bool) {
        let path = self.dir.path().join(name);
        if on {
            std::fs::write(path, "").unwrap();
        } else {
            std::fs::remove_file(path).unwrap();
        }
    }

    /// What Codex was asked for each turn, by every daemon.
    pub fn turns(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("codex.log"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["received"]["method"] == "turn/start")
            .map(|entry| entry["received"]["params"].clone())
            .collect()
    }

    pub fn until_turns(&self, count: usize) {
        until(&format!("turn {count} of Codex"), || {
            self.turns().len() >= count
        });
    }
}

pub fn until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while !done() {
        assert!(Instant::now() < deadline, "no {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub struct Daemon {
    pub child: Child,
    client: Arc<Client>,
    input: Input,
}

/// The daemon's standard input, which its app closes as it quits.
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

impl Drop for Daemon {
    /// SIGKILL: nothing of the daemon runs any more, nor gets to clean up.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    pub fn open(setup: &Setup) -> Self {
        Self::open_with(setup, &[])
    }

    pub fn open_with(setup: &Setup, variables: &[(&str, &Path)]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_orcharness-kerneld"))
            .arg(local::STDIO_ARG)
            .arg("--data")
            .arg(&setup.data)
            .env("ORCHARNESS_KERNEL_CODEX", setup.dir.path().join("codex"))
            .env(orcharness_kernel_host::model_catalog::REFRESH_ENV, "off")
            .envs(variables.iter().copied())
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
            client,
            input,
        }
    }

    /// A daemon whose session `TASK` had one turn and is closed again. The next turn waits.
    pub fn with_a_closed_session(setup: &Setup) -> Self {
        let daemon = Self::open(setup);
        setup.mark("release", true);
        daemon.start(setup, "plan", "Read the notes");
        daemon.until("turn.finished", 1);
        daemon.close();
        setup.mark("release", false);
        daemon
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.client.call(method, params, CALL_LIMIT)
    }

    /// Starts `TASK` in a copy of the project, with the model and effort Codex confirms.
    pub fn start(&self, setup: &Setup, mode: &str, message: &str) {
        let start = json!({
            "taskId": TASK, "repo": setup.project, "engine": "codex", "placement": "worktree",
            "permissionMode": mode, "system": null, "systemDigest": null,
            "consigne": message, "attachments": [], "model": "gpt-test",
            "effort": "low", "fast": null,
        });
        self.call("harness_start", start).unwrap();
    }

    /// A message on a closed session.
    pub fn say(&self, message: &str) {
        let resume = json!({
            "taskId": TASK, "consigne": message, "attachments": [], "model": null,
            "effort": null, "fast": null,
        });
        self.call("harness_resume", resume).unwrap();
    }

    /// The app quits: the daemon ends with it, as after the last line of its input.
    pub fn quit(mut self) {
        drop(self.input.0.lock().unwrap().take());
        assert!(self.child.wait().unwrap().success());
    }

    pub fn close(&self) {
        let closed = self.count("task.closed");
        self.call("harness_close", json!({ "taskId": TASK }))
            .unwrap();
        self.until("task.closed", closed + 1);
    }

    pub fn events(&self, kind: &str) -> Vec<Value> {
        let events = self
            .call("harness_journal", json!({ "limit": 1000, "taskId": TASK }))
            .unwrap();
        let events = events.as_array().unwrap().iter();
        events.filter(|e| e["kind"] == kind).cloned().collect()
    }

    pub fn count(&self, kind: &str) -> usize {
        self.events(kind).len()
    }

    pub fn until(&self, kind: &str, count: usize) {
        until(&format!("{kind} {count}"), || self.count(kind) >= count);
    }
}

/// Long enough for a turn that should not start to have been asked for.
pub fn settle() {
    std::thread::sleep(Duration::from_millis(1500));
}
