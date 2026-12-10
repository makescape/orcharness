use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::flags::Flags;
use orcharness_kernel::journal::Event;
use orcharness_kernel::permissions::{Answer, Approver, Card, Decision, Scope, StaticApprover};
use orcharness_kernel::{kernel, EventSink, Harness, HarnessConfig};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// The Python of the kernel, or `None` once the calling test is skipped: a
/// kernel needs a sandbox and Python 3.
#[track_caller]
pub(crate) fn python() -> Option<PathBuf> {
    use orcharness_kernel::sandbox::testing;
    testing::backend_or_skip()?;
    let found = kernel::find_python();
    if found.is_none() {
        testing::skip("the kernel needs Python 3, not found here");
    }
    found
}

/// Git cannot run in an AppContainer under the user's profile, where `%TEMP%` is: on
/// Windows, tests live outside it, under `C:\orcharness-tmp` (`sandbox_temp_root`).
pub(crate) fn tempdir() -> tempfile::TempDir {
    use orcharness_kernel::sandbox::testing;
    tempfile::Builder::new()
        .prefix(&testing::sandbox_test_prefix())
        .tempdir_in(testing::sandbox_temp_root())
        .unwrap()
}

// ---- Full turns through the harness -------------------------------------

#[derive(Default)]
pub(crate) struct Collect(pub(crate) Mutex<Vec<Event>>);

impl EventSink for Collect {
    fn publish(&self, event: &Event) {
        self.0.lock().unwrap().push(event.clone());
    }
}

/// Answers cards in order and remembers what it was asked.
pub(crate) struct Scripted(pub(crate) Mutex<Vec<Answer>>, pub(crate) Mutex<Vec<Card>>);

impl Scripted {
    pub(crate) fn new(answers: Vec<Answer>) -> Arc<Self> {
        Arc::new(Self(Mutex::new(answers), Mutex::new(vec![])))
    }
}

impl Approver for Scripted {
    fn decide(&self, card: &Card) -> Answer {
        self.1.lock().unwrap().push(card.clone());
        let mut answers = self.0.lock().unwrap();
        if answers.is_empty() {
            Decision::Deny {
                reason: "aucune réponse".into(),
            }
            .into()
        } else {
            answers.remove(0)
        }
    }
}

pub(crate) fn allow(scope: Scope) -> Answer {
    Answer {
        decision: Decision::Allow,
        scope,
    }
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub(crate) fn repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // The files are compared byte for byte, whatever the machine's git says
    // (Git for Windows sets it system-wide).
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("data.csv"), "ville,ventes\nLyon,3\nNantes,5\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

pub(crate) fn harness(dir: &Path, approver: Arc<dyn Approver>, sink: Arc<Collect>) -> Harness {
    Harness::open(HarnessConfig::new(dir.join("data")), approver, sink).unwrap()
}

pub(crate) fn harness_with_flags(dir: &Path, flags: &[&str], sink: Arc<Collect>) -> Harness {
    let data = dir.join("data");
    let mut config = HarnessConfig::new(&data);
    let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
    config.flags = Flags::load(&data, None, &flags).unwrap();
    Harness::open(config, Arc::new(StaticApprover(Decision::Allow)), sink).unwrap()
}

/// Runs one cell and returns its outcome (value or error).
pub(crate) fn cell(harness: &Harness, task: &mut orcharness_kernel::Task, code: &str) -> Value {
    let mut engine = ScriptedEngine::from_cells(&[code]);
    let summary = harness.run_turn(task, "Cherche", &mut engine).unwrap();
    assert_eq!(summary.executed, 1);
    let events = harness.journal().task_events(&task.id).unwrap();
    events
        .iter()
        .rev()
        .find(|e| e.kind == "kernel.result")
        .unwrap()
        .payload["outcome"]
        .clone()
}

/// Puts `hello-tool` in `dir` and returns what it prints.
#[cfg(unix)]
pub(crate) fn write_tool(dir: &Path) -> String {
    let path = dir.join("hello-tool");
    crate::executable_fixture::write(&path, "#!/bin/sh\necho tool-ok\n", 0o755);
    "tool-ok".into()
}

/// A real `.exe`: a `.cmd` here is refused, because `cmd` reads the parents of
/// the script and the kernel may only read the declared directory.
#[cfg(windows)]
pub(crate) fn write_tool(dir: &Path) -> String {
    let system = std::env::var("SystemRoot").unwrap();
    std::fs::copy(
        Path::new(&system).join("System32/hostname.exe"),
        dir.join("hello-tool.exe"),
    )
    .unwrap();
    let output = Command::new("hostname").output().unwrap();
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

pub(crate) fn task_tools(payload: &Value) -> usize {
    payload["toolchains"].as_array().map_or(0, Vec::len)
}
