//! Real kernel, real AppContainer, real git on Windows. Skipped (with a message)
//! when no Python 3 is installed.
#![cfg(windows)]
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::kernel::{self, ExecHandler, KernelConfig, KernelSupervisor, Outcome};
use orcharness_kernel::permissions::{Answer, Approver, Card, Decision};
use orcharness_kernel::protocol::Stream;
use orcharness_kernel::sandbox::testing;
use orcharness_kernel::{Harness, HarnessConfig, NullSink};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn python() -> Option<PathBuf> {
    let found = kernel::find_python();
    if found.is_none() {
        eprintln!("skipped: no Python 3 found");
    }
    found
}

#[derive(Default)]
struct Recorder {
    stdout: String,
    stderr: String,
}

impl ExecHandler for Recorder {
    fn on_output(&mut self, stream: Stream, text: &str) {
        match stream {
            Stream::Stdout => self.stdout.push_str(text),
            Stream::Stderr => self.stderr.push_str(text),
        }
    }
    fn on_host_call(&mut self, _method: &str, _params: &Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

/// Laid out like the real data directory: outside the user's profile (under
/// `C:\orcharness-tmp`), because git needs to `stat` every parent of its working directory.
struct Fixture {
    _data: tempfile::TempDir,
    secret: tempfile::TempDir,
    worktree: PathBuf,
    config: KernelConfig,
}

fn fixture(python: PathBuf) -> Fixture {
    let data = tempfile::Builder::new()
        .prefix(&testing::sandbox_test_prefix())
        .tempdir_in(testing::sandbox_temp_root())
        .unwrap();
    let base = data.path().to_path_buf();
    let worktree = base.join("worktrees").join("t");
    std::fs::create_dir_all(&worktree).unwrap();
    let secret = tempfile::tempdir().unwrap();
    std::fs::write(secret.path().join("id_rsa"), "secret").unwrap();
    let config = KernelConfig {
        python,
        python_env: None,
        task_id: "t".into(),
        worktree: worktree.clone(),
        runtime_dir: base.join("runtime"),
        scratch_dir: base.join("scratch"),
        denied_roots: vec![],
        extra_directories: Vec::new(),
        readable_roots: vec![],
        home: None,
        write_denied: vec![],
        git_protected: false,
        windows_guard: false,
        linux_absent_guard: None,
        tool_dirs: vec![],
        sandboxed: true,
        read_only: false,
        confined_in_container: false,
        exec_timeout: Duration::from_secs(30),
        interrupt_grace: Duration::from_millis(500),
        startup_timeout: Duration::from_secs(30),
        limits: kernel::KernelLimits::NONE,
        helpers: Vec::new(),
        retained_outputs: None,
        network: None,
        package_cache: None,
        login_path: true,
        git_identity: None,
        audit: None,
    };
    Fixture {
        _data: data,
        secret,
        worktree,
        config,
    }
}

fn run(kernel: &mut KernelSupervisor, code: &str) -> (Outcome, String) {
    let mut out = Recorder::default();
    let result = kernel.exec(code, &mut out).unwrap();
    let text = format!(
        "{}{}{}",
        out.stdout,
        out.stderr,
        result.error.unwrap_or_default()
    );
    (result.status, text)
}

#[test]
fn the_kernel_keeps_its_state_and_its_frames_survive_what_a_cell_prints() {
    let Some(python) = python() else { return };
    let env = fixture(python);
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap().unwrap();
    let (status, text) = run(
        &mut kernel,
        "import os, subprocess\nx = 41\nprint('bonjour é')",
    );
    assert_eq!(status, Outcome::Ok, "{text}");
    assert_eq!(text, "bonjour é\n");
    // Straight to fd 1 and through a child: neither may reach the frames.
    let (status, text) = run(
        &mut kernel,
        "os.write(1, b'garbage')\nsubprocess.run(['cmd', '/c', 'echo', 'garbage'])\nprint(x + 1)",
    );
    assert_eq!(status, Outcome::Ok, "{text}");
    assert!(text.contains("42"), "{text}");
}

#[test]
fn a_cell_stays_in_its_task() {
    let Some(python) = python() else { return };
    let env = fixture(python);
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap().unwrap();
    let secret = env.secret.path().join("id_rsa");
    let code = format!(
        r#"
import socket
open("written.txt", "w").write("ok")
def attempt(name, action):
    try:
        action()
        print(name, "LEAK")
    except OSError as error:
        print(name, type(error).__name__)
attempt("read", lambda: open({secret:?}).read())
attempt("write", lambda: open({outside:?}, "w").write("x"))
attempt("net", lambda: socket.create_connection(("1.1.1.1", 80), timeout=5))
"#,
        secret = secret.display().to_string(),
        outside = env.secret.path().join("w.txt").display().to_string(),
    );
    let (status, text) = run(&mut kernel, &code);
    assert_eq!(status, Outcome::Ok, "{text}");
    assert!(!text.contains("LEAK"), "{text}");
    assert_eq!(
        std::fs::read_to_string(env.worktree.join("written.txt")).unwrap(),
        "ok"
    );
}

/// Python 3.13+ gives a folder made with mode 0o700 a protected DACL for its owner,
/// SYSTEM and the administrators only: none for the container, which made the folder
/// but could then neither write in it nor remove it. `tempfile` asks for that mode.
#[test]
fn a_private_folder_of_a_cell_stays_writable_and_removable() {
    let Some(python) = python() else { return };
    let env = fixture(python);
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap().unwrap();
    let code = r#"
import os, pathlib, tempfile
temporary = tempfile.TemporaryDirectory(prefix="t-", dir=".")
pathlib.Path(temporary.name, "marker.txt").write_text("ok")
print("temporary", pathlib.Path(temporary.name, "marker.txt").read_text())
temporary.cleanup()
print("removed", not os.path.exists(temporary.name))
os.makedirs("private/inner", mode=0o700)
pathlib.Path("private/inner/file.txt").write_text("ok")
pathlib.Path("made", "deep").mkdir(mode=0o700, parents=True)
pathlib.Path("made/deep/file.txt").write_text("ok")
print("made", len(os.listdir("private/inner")) + len(os.listdir("made/deep")))
"#;
    let (status, text) = run(&mut kernel, code);
    assert_eq!(status, Outcome::Ok, "{text}");
    assert_eq!(text, "temporary ok\nremoved True\nmade 2\n");
    assert!(env.worktree.join("made/deep/file.txt").is_file());
}

#[test]
fn a_killed_kernel_is_restarted_and_its_children_die() {
    let Some(python) = python() else { return };
    let env = fixture(python);
    let mut config = env.config.clone();
    config.exec_timeout = Duration::from_secs(3);
    let mut kernel = KernelSupervisor::new(config);
    kernel.ensure_started().unwrap().unwrap();
    let code = r#"
import subprocess, sys, time
subprocess.Popen([sys.executable, "-c", "import time\nwhile True:\n    open('beat', 'a').write('x'); time.sleep(0.05)"])
while True:
    try:
        time.sleep(1)
    except KeyboardInterrupt:
        pass
"#;
    let (status, _) = run(&mut kernel, code);
    assert_eq!(status, Outcome::TimedOut);
    let beat = env.worktree.join("beat");
    std::thread::sleep(Duration::from_millis(500));
    let before = std::fs::metadata(&beat).unwrap().len();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(std::fs::metadata(&beat).unwrap().len(), before);
}

#[test]
fn a_kernel_is_alive_from_its_first_start_until_it_dies_even_between_two_cells() {
    let Some(python) = python() else { return };
    let env = fixture(python);
    let mut kernel = KernelSupervisor::new(env.config.clone());
    let probe = kernel.interrupter();
    assert!(!probe.kernel_alive(), "no process before the first cell");
    kernel.ensure_started().unwrap().unwrap();
    assert!(probe.kernel_alive());
    // The cell ends normally; the process dies after it, with nothing running.
    let (status, text) = run(
        &mut kernel,
        "import os, threading\nthreading.Timer(0.2, os._exit, [1]).start()",
    );
    assert_eq!(status, Outcome::Ok, "{text}");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while probe.kernel_alive() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!probe.kernel_alive(), "the process's death was not seen");
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// The repository lies under the user's profile, as it would in real use, with
/// the linked worktree in the data directory.
#[test]
fn git_runs_in_a_linked_worktree_of_a_repository_in_the_profile() {
    let Some(python) = python() else { return };
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path();
    git(repo, &["init", "-q"]);
    std::fs::write(repo.join("README"), "x\n").unwrap();
    git(repo, &["add", "README"]);
    git(repo, &["commit", "-q", "-m", "init"]);

    let mut env = fixture(python);
    std::fs::remove_dir(&env.worktree).unwrap();
    git(
        repo,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            &env.worktree.display().to_string(),
        ],
    );
    env.config.readable_roots = vec![repo.join(".git")];
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap().unwrap();
    let (status, text) = run(
        &mut kernel,
        "import subprocess\nopen('new.txt','w').write('x')\nr = subprocess.run(['git', 'status', '--short'], capture_output=True, text=True)\nprint(r.returncode, r.stdout, r.stderr)",
    );
    assert_eq!(status, Outcome::Ok, "{text}");
    assert!(text.starts_with('0') && text.contains("new.txt"), "{text}");
}

/// Answers cards in order and remembers what it was asked.
struct Scripted(Mutex<Vec<Answer>>, Mutex<Vec<Card>>);

impl Approver for Scripted {
    fn decide(&self, card: &Card) -> Answer {
        self.1.lock().unwrap().push(card.clone());
        self.0.lock().unwrap().remove(0)
    }
}

/// Python gives `\` on Windows and the policy refuses it, so that a protected
/// path has one spelling only: the kernel has to send `/`.
#[test]
fn write_file_reaches_a_subfolder_and_a_protected_one_asks_a_human() {
    if python().is_none() {
        return;
    }
    let repo_dir = tempfile::tempdir().unwrap();
    let repo = repo_dir.path();
    git(repo, &["init", "-q"]);
    std::fs::create_dir(repo.join(".github")).unwrap();
    std::fs::write(repo.join(".github/cd.yml"), "x\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "init"]);

    let data = tempfile::Builder::new()
        .prefix(&testing::sandbox_test_prefix())
        .tempdir_in(testing::sandbox_temp_root())
        .unwrap();
    let refused = || Decision::Deny {
        reason: "non".into(),
    };
    let approver = Arc::new(Scripted(
        Mutex::new(vec![
            Decision::Allow.into(),
            refused().into(),
            refused().into(),
        ]),
        Mutex::new(vec![]),
    ));
    let harness = Harness::open(
        HarnessConfig::new(data.path().join("data")),
        approver.clone(),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = harness.create_task(repo, "chemins", "HEAD").unwrap();
    let code = r#"
out = []
for path in ["rapport/mois/total.txt", ".github/ci.yml", r".github\deploy.yml", r"Z:\autre.txt"]:
    try:
        orcharness.write_file(path, "x")
        out.append("écrit")
    except HostError:
        out.append("refusé")
out
"#;
    let mut engine = ScriptedEngine::from_cells(&[code]);
    harness
        .run_turn(&mut task, "Écrit des fichiers", &mut engine)
        .unwrap();

    let events = harness.journal().events("chemins", 0, 1000).unwrap();
    let result = events.iter().find(|e| e.kind == "kernel.result").unwrap();
    assert_eq!(
        result.payload["outcome"]["value"], "['écrit', 'refusé', 'refusé', 'refusé']",
        "{}",
        result.payload
    );
    let worktree = data.path().join("data/worktrees/chemins");
    assert!(worktree.join("rapport/mois/total.txt").is_file());
    let written = std::fs::read_dir(worktree.join(".github")).unwrap().count();
    assert_eq!(written, 1, "only what the project had");
    let cards = approver.1.lock().unwrap();
    let summaries: Vec<&str> = cards.iter().skip(1).map(|c| c.summary.as_str()).collect();
    assert_eq!(
        summaries,
        [
            "protected path: .github/ci.yml",
            "protected path: .github/deploy.yml"
        ]
    );
}
