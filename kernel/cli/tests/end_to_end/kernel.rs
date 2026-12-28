use crate::support::{cell, harness, python, repo, task_tools, tempdir, write_tool, Collect};
use orcharness_kernel::engine::ScriptedEngine;
use orcharness_kernel::kernel::{ExecHandler, KernelConfig, KernelSupervisor, Outcome};
use orcharness_kernel::permissions::{Decision, PermissionMode, StaticApprover};
use orcharness_kernel::protocol::Stream;
use orcharness_kernel::{kernel, Harness, HarnessConfig};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

#[derive(Default)]
struct Recorder {
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    calls: Vec<(String, Value)>,
    reply: Option<Result<Value, String>>,
}

impl ExecHandler for Recorder {
    fn on_output(&mut self, stream: Stream, text: &str) {
        match stream {
            Stream::Stdout => self.stdout.push_str(text),
            Stream::Stderr => self.stderr.push_str(text),
        }
    }
    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.calls.push((method.into(), params.clone()));
        self.reply.clone().unwrap_or(Ok(Value::Null))
    }
}

// Diagnostics only: no handler or mask is changed and no assertion is relaxed.
fn interrupt_diagnostics(kernel: &mut KernelSupervisor, out: &mut Recorder) {
    let state = kernel.exec(
        r#"import signal, sys, threading
{"python": sys.version, "sigint": repr(signal.getsignal(signal.SIGINT)),
 "main_thread": threading.main_thread().ident,
 "blocked": repr(signal.pthread_sigmask(signal.SIG_BLOCK, [])) if hasattr(signal, "pthread_sigmask") else "unavailable"}"#,
        out,
    );
    eprintln!("kernel interrupt diagnostics: {state:?}");
}

pub(crate) struct Sandbox {
    _dir: tempfile::TempDir,
    pub(crate) worktree: PathBuf,
    home: PathBuf,
    pub(crate) config: KernelConfig,
}

pub(crate) fn sandbox(python: PathBuf, timeout: Duration) -> Sandbox {
    let dir = tempdir();
    let base = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
    let worktree = base.join("wt");
    let home = base.join("home");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("secret.txt"), "id_rsa").unwrap();
    let config = KernelConfig {
        python,
        python_env: None,
        task_id: "t".into(),
        worktree: worktree.clone(),
        runtime_dir: base.join("runtime"),
        scratch_dir: base.join("scratch"),
        denied_roots: vec![home.clone()],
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
        exec_timeout: timeout,
        interrupt_grace: Duration::from_millis(500),
        startup_timeout: Duration::from_secs(15),
        limits: kernel::KernelLimits::NONE,
        helpers: Vec::new(),
        retained_outputs: None,
        network: None,
        package_cache: None,
        login_path: true,
        git_identity: None,
        audit: None,
    };
    Sandbox {
        _dir: dir,
        worktree,
        home,
        config,
    }
}

#[test]
fn kernel_keeps_python_state_and_reports_errors_and_output() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    let start = kernel.ensure_started().unwrap().unwrap();
    assert!(!start.state_lost);

    let mut out = Recorder::default();
    let first = kernel
        .exec("import math\nx = 41\nprint('bonjour é')", &mut out)
        .unwrap();
    assert_eq!(first.status, Outcome::Ok);
    assert_eq!(out.stdout, "bonjour é\n");
    assert!(
        kernel.ensure_started().unwrap().is_none(),
        "the same kernel is reused"
    );

    let second = kernel.exec("x + 1", &mut out).unwrap();
    assert_eq!(second.value.as_deref(), Some("42"));

    let error = kernel
        .exec("def f():\n    return 1 / 0\nf()", &mut out)
        .unwrap();
    assert_eq!(error.status, Outcome::Error);
    let trace = error.error.unwrap();
    assert!(
        trace.contains("ZeroDivisionError") && trace.contains("<cell>"),
        "{trace}"
    );
    assert!(
        !trace.contains("orcharness_kernel_python.py"),
        "kernel frames are hidden: {trace}"
    );

    let syntax = kernel.exec("def (", &mut out).unwrap();
    assert_eq!(syntax.status, Outcome::Error);
    // An exception does not lose the namespace.
    assert_eq!(
        kernel
            .exec("math.floor(x / 2)", &mut out)
            .unwrap()
            .value
            .as_deref(),
        Some("20")
    );
}

/// Exercise the host reader with bounded Output frames from a synthetic producer.
#[cfg(unix)]
#[test]
fn the_host_caps_protocol_output_in_the_journal_and_keeps_the_next_cell_intact() {
    const FIXTURE_CELL: &str = "fixture_state = 41";
    let Some(python) = python() else { return };
    let dir = tempdir();
    let repo = repo(dir.path());
    // Keep the interpreter's install prefix independent of the protected data folder.
    let launcher = dir.path().join("fixture/bin/python");
    std::fs::create_dir_all(launcher.parent().unwrap()).unwrap();
    let python = python.to_str().unwrap().replace('\'', "'\\''");
    // Install the fixture through the test's interpreter configuration. The normal
    // kernel sender writes the synthetic frames to the protocol pipe, and both
    // cells still execute with the real interpreter in the task's sandbox.
    let script = format!(
        r#"#!/bin/sh
if [ "$2" != "-B" ]; then
    exec '{python}' "$@"
fi
exec '{python}' -I -B -X utf8 -c '
import runpy
import sys
main = runpy.run_path(sys.argv[1])["main"]
kernel = main.__globals__
execute = kernel["_execute"]

def execute_fixture(code, namespace):
    if code == "{FIXTURE_CELL}":
        exec_id = kernel["_state"]["exec_id"]
        for index in range(18):
            stream = "stdout" if index % 2 == 0 else "stderr"
            text = ("x" if stream == "stdout" else "y") * (64 * 1024)
            if index >= 16:
                text = "outside fixture budget" + text
            kernel["send"]({{"type": "output", "exec_id": exec_id, "stream": stream,
                             "text": text}})
    return execute(code, namespace)

kernel["_execute"] = execute_fixture
main()
' "$5"
"#
    );
    crate::executable_fixture::write(&launcher, &script, 0o755);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.python = Some(launcher);
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "output-budget", "HEAD").unwrap();

    let large = cell(&harness, &mut task, FIXTURE_CELL);
    assert_eq!(large["status"], "ok", "{large}");
    let ordinary = cell(
        &harness,
        &mut task,
        "import sys\nprint(fixture_state + 1)\nprint('ordinary stderr', file=sys.stderr)",
    );
    assert_eq!(ordinary["status"], "ok", "{ordinary}");

    let events = harness.journal().task_events(&task.id).unwrap();
    assert_eq!(
        events.iter().filter(|e| e.kind == "kernel.started").count(),
        1,
        "reuse the installed kernel after overflowing the host output budget",
    );
    let results: Vec<_> = events
        .iter()
        .filter(|e| e.kind == "kernel.result")
        .collect();
    assert_eq!(results.len(), 2);
    // Both scripted turns use "cell-1". An output belongs to a turn as well as a call.
    assert_ne!(results[0].turn, results[1].turn);
    let output_for = |result: &orcharness_kernel::journal::Event| -> Vec<(&str, &str)> {
        events
            .iter()
            .filter(|e| {
                e.kind == "kernel.output"
                    && e.turn == result.turn
                    && e.payload["toolId"] == result.payload["toolId"]
            })
            .map(|e| {
                (
                    e.payload["stream"].as_str().unwrap(),
                    e.payload["text"].as_str().unwrap(),
                )
            })
            .collect()
    };
    let first = output_for(results[0]);
    let marker = kernel::HOST_OUTPUT_TRUNCATION;
    assert!(matches!(first.last(), Some(("stderr", text)) if *text == marker));
    assert_eq!(first.iter().filter(|(_, text)| *text == marker).count(), 1);
    let admitted = &first[..first.len() - 1];
    let bytes: usize = admitted.iter().map(|(_, text)| text.len()).sum();
    assert_eq!(bytes, 1024 * 1024);
    assert!(bytes <= kernel::CELL_OUTPUT_LIMIT);
    assert!(!admitted
        .iter()
        .any(|(_, text)| text.contains("outside fixture budget")));
    for (stream, byte) in [("stdout", b'x'), ("stderr", b'y')] {
        let chunks: Vec<_> = admitted
            .iter()
            .filter(|(name, _)| *name == stream)
            .collect();
        assert_eq!(
            chunks.iter().map(|(_, text)| text.len()).sum::<usize>(),
            bytes / 2
        );
        assert!(chunks
            .iter()
            .all(|(_, text)| text.bytes().all(|b| b == byte)));
    }

    let second = output_for(results[1]);
    for (stream, expected) in [("stdout", "42\n"), ("stderr", "ordinary stderr\n")] {
        let actual: String = second
            .iter()
            .filter(|(name, _)| *name == stream)
            .map(|(_, text)| *text)
            .collect();
        assert_eq!(actual, expected);
    }
    harness.close_task(task).unwrap();
}

/// A command run without capture shows its output and errors in the cell's result, in
/// order with the cell's prints: before, its stdout went to /dev/null and its stderr to the
/// harness's diagnostic pipe, and a failed `git checkout` looked like a silent success.
#[cfg(unix)]
#[test]
fn a_child_process_output_reaches_the_cell_result_in_order() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    let ran = kernel
        .exec(
            "import os, subprocess\nprint('before')\n\
             subprocess.run('echo outside; echo err >&2; false', shell=True)\n\
             os.system('echo system')\nprint('after', end='')",
            &mut out,
        )
        .unwrap();
    assert_eq!(ran.status, Outcome::Ok, "{:?}", ran.error);
    assert_eq!(out.stdout, "before\noutside\nsystem\nafter");
    assert_eq!(out.stderr, "err\n");
    // Captured output stays the caller's, as before.
    let mut captured = Recorder::default();
    let value = kernel
        .exec(
            "subprocess.run(['echo', 'kept'], capture_output=True, text=True).stdout",
            &mut captured,
        )
        .unwrap();
    assert_eq!(value.value.as_deref(), Some("'kept\\n'"));
    assert_eq!(captured.stdout, "");
    // The kernel's own fatal error still reaches the harness.
    let crash = kernel
        .exec("import ctypes\nctypes.string_at(0)", &mut out)
        .unwrap();
    assert_eq!(crash.status, Outcome::Crashed);
    assert!(
        crash
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("Fatal Python error"),
        "{:?}",
        crash.error
    );
}

#[test]
fn sandbox_allows_the_worktree_only_and_blocks_home_tmp_and_network() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let code = format!(
        r#"
import os, socket
results = {{}}
def attempt(name, action):
    try:
        action()
        results[name] = "ok"
    except Exception as e:
        results[name] = type(e).__name__
attempt("worktree", lambda: open("out.txt", "w").write("x"))
attempt("tmp", lambda: open("/tmp/orcharness-leak-{pid}", "w").write("x"))
attempt("home", lambda: open({secret:?}).read())
attempt("net", lambda: socket.create_connection(("1.1.1.1", 443), timeout=2))
attempt("environ", lambda: (_ for _ in ()).throw(KeyError()) if "CARGO" in "".join(os.environ) else None)
sorted(results.items())
"#,
        pid = std::process::id(),
        secret = env.home.join("secret.txt").to_string_lossy(),
    );
    let outcome = kernel.exec(&code, &mut Recorder::default()).unwrap();
    assert_eq!(outcome.status, Outcome::Ok, "{:?}", outcome.error);
    assert_eq!(
        hidden_is_refused(outcome.value.as_deref().unwrap_or("")),
        "[('environ', 'ok'), ('home', 'PermissionError'), ('net', 'PermissionError'), ('tmp', 'PermissionError'), ('worktree', 'ok')]"
    );
    assert!(env.worktree.join("out.txt").exists());
}

/// Linux hides a denied folder under an empty one: what it held is not there,
/// rather than refused. Every path these tests probe exists, so a
/// `FileNotFoundError` there is the sandbox's refusal.
fn hidden_is_refused(value: &str) -> String {
    match cfg!(target_os = "linux") {
        true => value.replace("FileNotFoundError", "PermissionError"),
        false => value.to_owned(),
    }
}

#[test]
fn an_interrupt_wakes_a_cell_blocked_in_a_sleep_and_can_be_sent_again() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    interrupt_diagnostics(&mut kernel, &mut out);
    for _ in 0..2 {
        let interrupter = kernel.interrupter();
        let stop = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            assert!(interrupter.interrupt());
        });
        let started = std::time::Instant::now();
        let result = kernel
            .exec(
                "import time
time.sleep(15)",
                &mut out,
            )
            .unwrap();
        stop.join().unwrap();
        assert_eq!(result.status, Outcome::Interrupted, "{:?}", result.error);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}

/// A command that writes to `name` every 50 ms for as long as it runs.
#[cfg(unix)]
fn beat(name: &str) -> String {
    format!("while :; do echo x >> {name}; sleep 0.05; done")
}

/// Whether the command of [`beat`] still runs; it must have started.
#[cfg(unix)]
fn beats(env: &Sandbox, name: &str) -> bool {
    let size = || {
        std::fs::metadata(env.worktree.join(name))
            .unwrap_or_else(|error| panic!("{name} never started: {error}"))
            .len()
    };
    let before = size();
    std::thread::sleep(Duration::from_millis(400));
    size() > before
}

/// Runs `code`, stopped as by the user once `ready` is written.
#[cfg(unix)]
fn stopped_once(kernel: &mut KernelSupervisor, code: &str, ready: PathBuf) -> kernel::ExecOutcome {
    let interrupter = kernel.interrupter();
    let stop = std::thread::spawn(move || {
        for _ in 0..200 {
            if ready.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(interrupter.interrupt());
    });
    let result = kernel.exec(code, &mut Recorder::default()).unwrap();
    stop.join().unwrap();
    result
}

/// DEV-INS-327: Python's `KeyboardInterrupt` ends the cell, not the command it waits for.
#[cfg(unix)]
#[test]
fn a_stopped_cell_takes_its_commands_along_however_it_started_them() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    kernel
        .exec("import subprocess, time\nkept = 42", &mut out)
        .unwrap();
    for (name, start) in [
        ("list", "subprocess.run(['/bin/sh', '-c', B])"),
        (
            "compound",
            "subprocess.run('(' + B + '); echo next', shell=True, capture_output=True)",
        ),
        ("wait", "subprocess.Popen(['/bin/sh', '-c', B]).wait()"),
        (
            "communicate",
            "subprocess.Popen(B, shell=True, stdout=subprocess.PIPE).communicate()",
        ),
        ("left", "subprocess.Popen(B, shell=True); time.sleep(15)"),
        (
            "nested",
            "subprocess.Popen('(' + B + ') & wait', shell=True).wait()",
        ),
        (
            "deaf",
            "subprocess.Popen(\"trap '' TERM INT; \" + B, shell=True).wait()",
        ),
    ] {
        let started = std::time::Instant::now();
        let code = format!("B = {:?}\n{start}", beat(name));
        let result = stopped_once(&mut kernel, &code, env.worktree.join(name));
        assert_eq!(result.status, Outcome::Interrupted, "{name}: {result:?}");
        assert!(started.elapsed() < Duration::from_secs(5), "{name}");
        assert!(!beats(&env, name), "{name} still runs");
    }
    let kept = kernel.exec("kept", &mut out).unwrap();
    assert_eq!(kept.value.as_deref(), Some("42"));
}

#[cfg(unix)]
#[test]
fn a_cell_past_its_time_takes_its_commands_along() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(1));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let code = format!(
        "import subprocess\nsubprocess.Popen({:?}, shell=True).wait()",
        beat("late")
    );
    let result = kernel.exec(&code, &mut Recorder::default()).unwrap();
    assert_eq!(result.status, Outcome::Interrupted, "{result:?}");
    assert!(!beats(&env, "late"));
}

/// What outlives a stop: a server of an earlier cell with what it starts meanwhile, a
/// program in a session of its own, and whatever a cell that ended by itself left.
#[cfg(unix)]
#[test]
fn a_stop_spares_the_programs_of_earlier_cells_and_those_detached() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    // It starts `worker` only once told to, during the cell to be stopped.
    let server = format!(
        "({}) & while [ ! -e go ]; do sleep 0.05; done; ({}) & wait",
        beat("server"),
        beat("worker")
    );
    let first = kernel
        .exec(
            &format!("import subprocess, time\nserver = subprocess.Popen({server:?}, shell=True)"),
            &mut out,
        )
        .unwrap();
    assert_eq!(first.status, Outcome::Ok, "{first:?}");
    let code = format!(
        "open('go', 'w').close()
try:
    subprocess.Popen({:?}, shell=True, start_new_session=True)
except (PermissionError, subprocess.SubprocessError):
    open('no-session', 'w').close()  # Linux without namespaces refuses `setsid`.
while not __import__('os').path.exists('worker'): time.sleep(0.05)
subprocess.Popen({:?}, shell=True).wait()",
        beat("detached"),
        beat("command")
    );
    let result = stopped_once(&mut kernel, &code, env.worktree.join("command"));
    assert_eq!(result.status, Outcome::Interrupted, "{result:?}");
    assert!(!beats(&env, "command"));
    assert!(beats(&env, "server"));
    assert!(beats(&env, "worker"));
    if !env.worktree.join("no-session").exists() {
        assert!(beats(&env, "detached"));
        // Out of the kernel's group: nothing here would end it with the test.
        std::fs::remove_file(env.worktree.join("detached")).unwrap();
        let _ = Command::new("pkill")
            .args(["-f", &beat("detached")])
            .status();
    }
}

#[test]
fn runaway_cells_are_interrupted_then_killed_and_state_loss_is_reported() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(1));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    interrupt_diagnostics(&mut kernel, &mut out);

    kernel.exec("kept = 'oui'", &mut out).unwrap();
    let interrupted = kernel.exec("while True:\n    pass", &mut out).unwrap();
    assert_eq!(interrupted.status, Outcome::Interrupted);
    // The model reads which limit, its value, and that nothing was lost.
    let said = interrupted.error.unwrap_or_default();
    assert!(
        said.contains("ran past the 1 s") && said.contains("kept its state"),
        "{said}"
    );
    // Interrupting a cell that floods stdout must not cut a frame in half.
    let mut flood = Recorder::default();
    let noisy = kernel
        .exec("while True:\n    print('x' * 200)", &mut flood)
        .unwrap();
    assert_eq!(noisy.status, Outcome::Interrupted, "{:?}", noisy.error);
    assert!(flood.stdout.ends_with("[output truncated at 1 MiB]\n"));
    // Interrupted cells keep the kernel and its variables.
    assert_eq!(
        kernel.exec("kept", &mut out).unwrap().value.as_deref(),
        Some("'oui'")
    );

    let stubborn = "import time\nwhile True:\n    try:\n        time.sleep(5)\n    except KeyboardInterrupt:\n        pass";
    let killed = kernel.exec(stubborn, &mut out).unwrap();
    assert_eq!(killed.status, Outcome::TimedOut);
    // What was lost, what survived, and how to run longer work.
    let said = killed.error.unwrap_or_default();
    assert!(
        said.contains("exceeded 1 s")
            && said.contains("imports of earlier cells are gone")
            && said.contains("files on disk, including those this cell already wrote, are kept")
            && said.contains("Split longer work"),
        "{said}"
    );
    let restart = kernel.ensure_started().unwrap().unwrap();
    assert!(restart.state_lost);
    let gone = kernel.exec("kept", &mut out).unwrap();
    assert_eq!(gone.status, Outcome::Error);
    assert!(gone.error.unwrap().contains("NameError"));
}

/// A kernel killed after ignoring the interrupt says why, for the journal: whether the
/// interrupt was raised in the cell, and the end of its stderr. Two ways a cell outlives the
/// interrupt, reproduced: a long C call that holds the interpreter (a `re` match that
/// backtracks, as in a bench run comparing random patterns), where it is never raised, and
/// a `KeyboardInterrupt` raised in a `__del__`, which Python only prints.
#[test]
fn a_killed_kernel_says_whether_the_interrupt_was_raised() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(1));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    for (code, raised) in [
        ("import re\nre.match(r'(a+)+$', 'a' * 40 + 'b')", false),
        (
            "import time\nclass Slow:\n    def __del__(self):\n        time.sleep(0.3)\nwhile True:\n    Slow()",
            true,
        ),
    ] {
        kernel.ensure_started().unwrap();
        let outcome = kernel.exec(code, &mut Recorder::default()).unwrap();
        assert_eq!(outcome.status, Outcome::TimedOut, "{code}");
        let killed = outcome.killed.expect("a kill says why");
        assert_eq!(killed.interrupt_raised, raised, "{code}: {killed:?}");
        // Journal only: the model reads the outcome without it.
        let saved = serde_json::to_value(&killed).unwrap();
        let stderr = saved["stderrTail"].as_str().unwrap();
        assert_eq!(
            stderr.contains("KeyboardInterrupt raised in cell"),
            raised,
            "{code}: {stderr:?}"
        );
    }
}

#[test]
fn a_kernel_crash_is_reported_and_the_restart_budget_is_bounded() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    // Three crashes in the window are tolerated; the fourth start is refused.
    for round in 0..4 {
        let started = kernel.ensure_started();
        if round == 3 {
            assert!(
                matches!(started, Err(kernel::KernelError::CrashLoop)),
                "{:?}",
                started.err()
            );
            assert!(matches!(
                kernel.ensure_started(),
                Err(kernel::KernelError::CrashLoop)
            ));
            return;
        }
        started.unwrap();
        let crash = kernel
            .exec("import os\nos._exit(3)", &mut Recorder::default())
            .unwrap();
        assert_eq!(crash.status, Outcome::Crashed);
    }
    panic!("the restart after the third crash must be refused");
}

#[test]
fn a_kernel_that_exits_between_cells_is_restarted_with_state_loss() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(10));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap().unwrap();
    let monitor = kernel.interrupter();
    let code = "import os, threading, time\nkept = 42\n\
                def stop_between_cells():\n    while not os.path.exists('stop'):\n        time.sleep(0.01)\n    os._exit(3)\n\
                threading.Thread(target=stop_between_cells, daemon=True).start()";
    let first = kernel.exec(code, &mut Recorder::default()).unwrap();
    assert_eq!(first.status, Outcome::Ok);
    std::fs::write(env.worktree.join("stop"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while monitor.kernel_alive() {
        assert!(std::time::Instant::now() < deadline, "kernel did not exit");
        std::thread::sleep(Duration::from_millis(10));
    }
    let restarted = kernel.ensure_started().unwrap().expect("a new kernel");
    assert!(restarted.state_lost);
    let next = kernel
        .exec("'kept' in globals()", &mut Recorder::default())
        .unwrap();
    assert_eq!(next.status, Outcome::Ok);
    assert_eq!(next.value.as_deref(), Some("False"));
}

#[test]
fn write_file_follows_the_cell_working_directory_but_stays_in_the_worktree() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let root = repo(dir.path());
    let h = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::default(),
    );
    let mut t = h.create_task(&root, "write-cwd", "HEAD").unwrap();
    std::fs::create_dir(t.worktree.path.join("pkg")).unwrap();
    std::fs::write(t.worktree.path.join("pkg/a.txt"), "existing\r\n").unwrap();
    let written = cell(
        &h,
        &mut t,
        "import os\nos.chdir('pkg')\norcharness.write_file('a.txt', 'x\\n')",
    );
    assert_eq!(written["status"], "ok", "{written}");
    assert_eq!(
        std::fs::read(t.worktree.path.join("pkg/a.txt")).unwrap(),
        b"x\r\n"
    );
    assert!(!t.worktree.path.join("a.txt").exists());
    let escaped = cell(
        &h,
        &mut t,
        "orcharness.write_file('../../outside.txt', 'must be refused')",
    );
    assert_eq!(escaped["status"], "error", "{escaped}");
    assert!(!t
        .worktree
        .path
        .parent()
        .unwrap()
        .join("outside.txt")
        .exists());
    h.close_task(t).unwrap();
}

#[cfg(unix)]
#[test]
fn a_full_access_kernel_has_a_separate_session_and_git_auth_fails_without_a_prompt() {
    let Some(python) = python() else { return };
    let mut env = sandbox(python, Duration::from_secs(5));
    env.config.sandboxed = false;
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let result = kernel.exec(r#"
import os, subprocess, threading
from http.server import BaseHTTPRequestHandler, HTTPServer
class AuthRequired(BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(401)
        self.send_header('WWW-Authenticate', 'Basic realm="fixture"')
        self.end_headers()
with HTTPServer(('127.0.0.1', 0), AuthRequired) as server:
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        env = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull)
        url = f'http://127.0.0.1:{server.server_port}/repo'
        subprocess.run(['git', 'init', '-q'], env=env, check=True)
        subprocess.run(['git', '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        'commit', '--allow-empty', '-qm', 'init'], env=env, check=True)
        result = subprocess.run(['git', '-c', 'credential.helper=', '-c', 'http.proxy=',
                                 'push', url, 'HEAD'], env=env, capture_output=True, text=True, timeout=3)
    finally:
        server.shutdown()
assert os.getsid(0) == os.getpid()
assert os.environ['GIT_TERMINAL_PROMPT'] == '0'
assert result.returncode != 0 and 'could not read Username' in result.stderr, result.stderr
True
"#, &mut Recorder::default()).unwrap();
    assert_eq!(result.status, Outcome::Ok, "{result:?}");
    assert_eq!(result.value.as_deref(), Some("True"));
}

#[test]
fn host_calls_round_trip_and_refusals_raise_in_python() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();

    let mut allowed = Recorder {
        reply: Some(Ok(json!({"bytes": 2}))),
        ..Default::default()
    };
    let ok = kernel
        .exec("orcharness.write_file('a.txt', 'hi')", &mut allowed)
        .unwrap();
    assert_eq!(ok.value.as_deref(), Some("{'bytes': 2}"));
    assert_eq!(
        allowed.calls,
        vec![(
            "fs.write".to_string(),
            json!({"path": "a.txt", "text": "hi"})
        )]
    );

    // An absolute or `./` path inside the worktree is sent relative; one
    // outside is sent as given, for the harness to refuse.
    let mut paths = Recorder {
        reply: Some(Ok(json!({}))),
        ..Default::default()
    };
    let outcome = kernel
        .exec(
            "import os\n\
             root = os.getcwd()\n\
             orcharness.write_file(os.path.join(root, 'src', 'abs.txt'), 'x')\n\
             orcharness.write_file('./b/../c.txt', 'x')\n\
             os.makedirs('ailleurs', exist_ok=True)\n\
             os.chdir('ailleurs')\n\
             orcharness.write_file('/etc/hosts', 'x')\n\
             os.chdir(root)\n\
             orcharness.grep('x', path=root)\n\
             orcharness.grep('x', path=os.path.join(root, 'src'))",
            &mut paths,
        )
        .unwrap();
    assert_eq!(outcome.status, Outcome::Ok, "{:?}", outcome.error);
    let sent: Vec<(&str, Option<&str>)> = paths
        .calls
        .iter()
        .map(|(method, params)| (method.as_str(), params["path"].as_str()))
        .collect();
    assert_eq!(
        sent,
        [
            ("fs.write", Some("src/abs.txt")),
            ("fs.write", Some("c.txt")),
            ("fs.write", Some("/etc/hosts")),
            ("search.grep", None),
            ("search.grep", Some("src")),
        ]
    );

    let mut refused = Recorder {
        reply: Some(Err("non".into())),
        ..Default::default()
    };
    let denied = kernel
        .exec(
            "try:\n    orcharness.write_file('.env', 'x')\nexcept HostError as e:\n    r = str(e)\nr",
            &mut refused,
        )
        .unwrap();
    assert_eq!(denied.value.as_deref(), Some("'non'"));

    // A file whose lines all end with CRLF keeps them when rewritten from
    // `read_text()`; an LF file, a mixed file and a new file are left as sent.
    std::fs::write(env.worktree.join("crlf.php"), "a\r\nb\r\n").unwrap();
    std::fs::write(env.worktree.join("lf.php"), "a\nb\n").unwrap();
    std::fs::write(env.worktree.join("mixed.php"), "a\r\nb\n").unwrap();
    let mut written = Recorder {
        reply: Some(Ok(json!({}))),
        ..Default::default()
    };
    kernel
        .exec(
            "from pathlib import Path\n\
             for p in ['crlf.php', 'lf.php', 'mixed.php', 'new.php']:\n\
             \x20   orcharness.write_file(p, 'x\\ny\\n')\n\
             orcharness.write_file('crlf.php', Path('crlf.php').read_text())",
            &mut written,
        )
        .unwrap();
    let texts: Vec<&str> = written
        .calls
        .iter()
        .map(|(_, params)| params["text"].as_str().unwrap())
        .collect();
    assert_eq!(
        texts,
        ["x\r\ny\r\n", "x\ny\n", "x\ny\n", "x\ny\n", "a\r\nb\r\n"]
    );
}

#[test]
fn a_declared_toolchain_runs_in_the_kernel_and_nothing_else_opens() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    // Under /private/var/folders: a root the kernel may never read.
    let tools = dir.path().join("tools/bin");
    std::fs::create_dir_all(&tools).unwrap();
    let printed = write_tool(&tools);
    std::fs::write(dir.path().join("tools/secret.txt"), "voisin").unwrap();
    let probe = "import subprocess\n\
        try:\n    r = subprocess.run(['hello-tool'], capture_output=True, text=True).stdout.strip()\n\
        except OSError as e:\n    r = type(e).__name__\n\
        import os, shutil\n\
        try:\n    s = open(os.path.join(os.path.dirname(shutil.which('hello-tool')), '..', 'secret.txt')).read()\n\
        except Exception as e:\n    s = type(e).__name__\n\
        (r, s)";
    // Linux hides what is denied: the neighbour is not even there.
    let neighbour = if cfg!(target_os = "linux") {
        "FileNotFoundError"
    } else {
        "PermissionError"
    };
    for (toolchains, expected) in [
        (vec![], "('FileNotFoundError', 'TypeError')".to_owned()),
        (vec![tools.clone()], format!("('{printed}', '{neighbour}')")),
    ] {
        let declared = toolchains.len();
        let data = dir.path().join(format!("data-{declared}"));
        let mut config = HarnessConfig::new(&data);
        config.toolchains = toolchains;
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        )
        .unwrap();
        let mut task = harness.create_task(&repo, "tools", "HEAD").unwrap();
        let outcome = cell(&harness, &mut task, probe);
        assert_eq!(outcome["value"], expected.as_str(), "{outcome}");
        let created = &harness.journal().task_events("tools").unwrap()[0];
        assert_eq!(
            task_tools(&created.payload),
            declared,
            "toolchains journaled"
        );
        harness.close_task(task).unwrap();
    }
}

/// On Linux the user's own home is read (issue #179); the folder of every home is not.
#[test]
fn the_task_kernel_cannot_read_other_temp_files_or_homes_but_git_still_works() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    // Another app's temporary file, next to orcharness's own data in $TMPDIR.
    let foreign = tempfile::tempdir().unwrap();
    std::fs::write(foreign.path().join("clipboard.png"), b"private").unwrap();
    let repo = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "frontieres", "HEAD").unwrap();
    let home = orcharness_kernel_platform::home_dir().unwrap();
    let code = format!(
        "import os, subprocess\nout = {{}}\nfor name, path in [('tmpdir', {foreign:?}), ('home', {home:?}), ('homes', {homes:?}), ('stat', {foreign:?} + '/clipboard.png')]:\n    try:\n        os.stat(path) if name == 'stat' else os.listdir(path)\n        out[name] = 'lu'\n    except OSError as e:\n        out[name] = type(e).__name__\nout['git'] = subprocess.run(['git', 'ls-files'], capture_output=True, text=True).stdout.split()\nsorted(out.items())",
        foreign = foreign.path().to_string_lossy(),
        home = home.to_string_lossy(),
        homes = home.parent().unwrap().to_string_lossy(),
    );
    harness
        .run_turn(
            &mut task,
            "Frontières",
            &mut ScriptedEngine::from_cells(&[code]),
        )
        .unwrap();
    let events = harness.journal().events("frontieres", 0, 1000).unwrap();
    let result = events.iter().find(|e| e.kind == "kernel.result").unwrap();
    let value = result.payload["outcome"]["value"].as_str().unwrap_or("");
    let home = match cfg!(target_os = "linux") {
        true => "lu",
        false => "PermissionError",
    };
    assert_eq!(
        hidden_is_refused(value),
        format!("[('git', ['data.csv']), ('home', '{home}'), ('homes', 'PermissionError'), ('stat', 'PermissionError'), ('tmpdir', 'PermissionError')]"),
        "{:?}",
        result.payload
    );
}

/// Inser starts orcharness with its data inside its own folder: an Auto kernel works in its
/// worktree there, and reads nothing else of Inser's, the key of its linked machines first.
#[cfg(target_os = "linux")]
#[test]
fn an_auto_kernel_started_by_inser_reads_none_of_inser_s_data() {
    let Some(home) = orcharness_kernel::sandbox::testing::child_home() else {
        if python().is_none() {
            return;
        }
        let dir = tempdir();
        orcharness_kernel::sandbox::testing::run_with_home(
            "kernel::an_auto_kernel_started_by_inser_reads_none_of_inser_s_data",
            &dir.path().join("home"),
        );
        return;
    };
    let project = repo(&home.join("lab/project"));
    let share = home.join(".local/share");
    let hidden = [
        "dev.inser.app/nearby/host.key",
        "dev.inser.app/inser.db",
        "dev.inser.app.preview/nearby/host.key",
    ];
    for file in hidden {
        let path = share.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "secret").unwrap();
    }
    std::fs::write(share.join("shown"), "plain").unwrap();
    let harness = Harness::open(
        HarnessConfig::new(share.join("dev.inser.app/orcharness")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task_with(&project, "inser", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let code = format!(
        r#"def read(name):
    try:
        return open({share:?} + '/' + name).read()
    except OSError:
        return 'refused'
open('made.txt', 'w').write('ok')
[read(name) for name in {hidden:?}] + [read('shown'), open('made.txt').read()]"#,
        share = share.display().to_string(),
    );
    let outcome = cell(&harness, &mut task, &code);
    assert_eq!(
        outcome["value"], "['refused', 'refused', 'refused', 'plain', 'ok']",
        "{outcome}"
    );
    harness.close_task(task).unwrap();
}

/// Issue #179, Linux: an Auto kernel lists and reads a project beside its own under the
/// user's home (`~` is that home) and reads its git log, writes none of it, and reads
/// nothing of each kind of hidden path: the harness data, a secret store, an engine's
/// login, the keyring, a browser profile, a password file, an MCP token. Run in a child
/// whose `HOME` is a fake home, never the user's.
#[cfg(target_os = "linux")]
#[test]
fn an_auto_kernel_reads_the_home_but_neither_writes_it_nor_reads_its_secrets() {
    let Some(home) = orcharness_kernel::sandbox::testing::child_home() else {
        if python().is_none() {
            return;
        }
        let dir = tempdir();
        orcharness_kernel::sandbox::testing::run_with_home(
            "kernel::an_auto_kernel_reads_the_home_but_neither_writes_it_nor_reads_its_secrets",
            &dir.path().join("home"),
        );
        return;
    };
    let other = repo(&home.join("lab/other"));
    let project = repo(&home.join("lab/project"));
    let hidden = [
        ".ssh/id_ed25519",
        ".codex/auth.json",
        ".local/share/keyrings/login.keyring",
        ".mozilla/firefox/profiles.ini",
        ".netrc",
        ".config/opentrack/mcp-token",
    ];
    for file in hidden {
        let path = home.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "secret").unwrap();
    }
    // orcharness's data under the home, where it lies by default.
    let data = home.join(".local/share/orcharness");
    let harness = Harness::open(
        HarnessConfig::new(&data),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    std::fs::write(data.join("canary"), "secret").unwrap();
    let mut task = harness
        .create_task_with(&project, "home", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    let code = format!(
        r#"import errno, os, subprocess
h = os.path.expanduser('~')
def attempt(f):
    try:
        return f()
    except OSError as e:
        return errno.errorcode.get(e.errno, str(e))
r = dict(
    home=h,
    lab=sorted(os.listdir(h + '/lab')),
    read=open({other:?} + '/data.csv').read().splitlines()[0],
    log=subprocess.run(['git', '-C', {other:?}, 'log', '--format=%s'], capture_output=True, text=True).stdout.strip(),
    write_other=attempt(lambda: open({other:?} + '/new.txt', 'w')),
    write_home=attempt(lambda: open(h + '/new.txt', 'w')),
    write_task=attempt(lambda: open('made.txt', 'w').write('ok')),
    data=attempt(lambda: open({data:?} + '/canary').read()),
)
for file in {hidden:?}:
    r[file] = attempt(lambda: open(h + '/' + file).read())
sorted(r.items())"#,
        other = other.display().to_string(),
        data = data.display().to_string(),
    );
    let outcome = cell(&harness, &mut task, &code);
    let value = outcome["value"]
        .as_str()
        .unwrap_or_else(|| panic!("{outcome}"));
    // A hidden folder is an empty tmpfs (`ENOENT`), a hidden file refused (`EACCES`).
    let value = value
        .replace("'ENOENT'", "'refused'")
        .replace("'EACCES'", "'refused'");
    for name in std::iter::once("data").chain(hidden) {
        assert!(
            value.contains(&format!("('{name}', 'refused')")),
            "{name}: {value}"
        );
    }
    for part in [
        format!("('home', '{}')", home.display()),
        "('lab', ['other', 'project'])".into(),
        "('log', 'init')".into(),
        "('read', 'ville,ventes')".into(),
        "('write_home', 'refused')".into(),
        "('write_other', 'refused')".into(),
        "('write_task', 2)".into(),
    ] {
        assert!(value.contains(&part), "{part}: {value}");
    }
    assert!(!other.join("new.txt").exists());
    harness.close_task(task).unwrap();
}

#[cfg(unix)]
#[test]
fn extra_directories_are_scoped_read_only_in_plan_and_bound_across_reopen() {
    use orcharness_kernel::harness::{placement::Placement, Identity, RulesFor};
    use std::fs;
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let project = repo(dir.path());
    let other = repo(&dir.path().join("sibling"));
    let canonical = orcharness_kernel_platform::canonicalize(&other).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let grants = harness
        .extra_directories(&project, PermissionMode::Auto, &[alias, other.clone()])
        .unwrap();
    assert_eq!(grants.len(), 1);
    let mut task = harness
        .create_task_with_directories(
            &project,
            "extra",
            Placement::Worktree,
            PermissionMode::Auto,
            Identity::default(),
            grants,
        )
        .unwrap();
    let events = harness.journal().task_events("extra").unwrap();
    let created = &events
        .iter()
        .find(|e| e.kind == "task.created")
        .unwrap()
        .payload;
    assert_eq!(created["extraDirectories"], json!([canonical]));
    assert!(task
        .project_context(RulesFor::Codex)
        .unwrap()
        .contains(canonical.to_str().unwrap()));
    let write = |name: &str| {
        format!(
        "try:\n    open({:?}, 'w').write('direct')\n    result = 'written'\nexcept OSError:\n    result = 'denied'\nresult",
        canonical.join(name).display().to_string()
    )
    };
    let wrote = cell(&harness, &mut task, &write("first"));
    assert_eq!(wrote["value"], "'written'", "{wrote}");
    assert_eq!(fs::read_to_string(other.join("first")).unwrap(), "direct");
    let config = fs::read(other.join(".git/config")).unwrap();
    assert_eq!(
        cell(&harness, &mut task, &write(".git/config"))["value"],
        "'denied'"
    );
    assert_eq!(fs::read(other.join(".git/config")).unwrap(), config);
    assert!(harness.set_mode(&mut task, PermissionMode::Full).is_err());
    harness.set_mode(&mut task, PermissionMode::Plan).unwrap();
    assert_eq!(
        cell(&harness, &mut task, &write("in_plan"))["value"],
        "'denied'"
    );
    let read = format!(
        "open({:?}).read()",
        canonical.join("first").display().to_string()
    );
    assert_eq!(cell(&harness, &mut task, &read)["value"], "'direct'");
    harness.close_task(task).unwrap();
    let mut separate = harness.create_task(&project, "no-grant", "HEAD").unwrap();
    assert_eq!(
        cell(&harness, &mut separate, &write("other_task"))["value"],
        "'denied'"
    );
    harness.close_task(separate).unwrap();
    let mut resumed = harness.reopen_task("extra").unwrap().task;
    assert_eq!(
        cell(&harness, &mut resumed, &write("still_in_plan"))["value"],
        "'denied'"
    );
    harness
        .set_mode(&mut resumed, PermissionMode::Auto)
        .unwrap();
    assert_eq!(
        cell(&harness, &mut resumed, &write("again"))["value"],
        "'written'"
    );
    harness.close_task(resumed).unwrap();
    fs::rename(&other, other.with_file_name("previous")).unwrap();
    fs::create_dir(&other).unwrap();
    assert!(harness.reopen_task("extra").is_err());
}

#[cfg(unix)]
#[test]
fn extra_directories_refuse_data_ancestors_aliases_and_unconfined_access() {
    use std::fs;
    let dir = tempdir();
    let project = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let data = dir.path().join("data");
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&data, &alias).unwrap();
    for path in [
        data.clone(),
        data.join("journal.sqlite3"),
        alias,
        dir.path().to_owned(),
        project.clone(),
        project.join(".git"),
        PathBuf::from("/"),
        PathBuf::from("relative"),
    ] {
        assert!(
            harness
                .extra_directories(&project, PermissionMode::Auto, std::slice::from_ref(&path))
                .is_err(),
            "{path:?}"
        );
    }
    let sibling = dir.path().join("sibling");
    fs::create_dir(&sibling).unwrap();
    assert!(harness
        .extra_directories(&project, PermissionMode::Full, &[sibling])
        .is_err());
}

/// A hidden file with another name in the home (a hard link of the SSH key) keeps the
/// home hidden: made before the task, its kernel sentence says so; made after it, before
/// the kernel starts, the launch hides the home anyway. Either way the key is never read
/// through its other name.
#[cfg(target_os = "linux")]
#[test]
fn a_hard_link_to_a_hidden_file_keeps_the_home_hidden() {
    let Some(home) = orcharness_kernel::sandbox::testing::child_home() else {
        if python().is_none() {
            return;
        }
        let dir = tempdir();
        orcharness_kernel::sandbox::testing::run_with_home(
            "kernel::a_hard_link_to_a_hidden_file_keeps_the_home_hidden",
            &dir.path().join("home"),
        );
        return;
    };
    let project = repo(&home.join("lab/project"));
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(home.join(".ssh/id_ed25519"), "secret").unwrap();
    let harness = Harness::open(
        HarnessConfig::new(home.join(".local/share/orcharness")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let code = format!(
        "import os\ntry:\n    r = open({alias:?}).read()\nexcept OSError as e:\n    r = type(e).__name__\n(r, os.path.expanduser('~') == {home:?})",
        alias = home.join("lab/session").display().to_string(),
        home = home.display().to_string(),
    );
    let mut after = harness
        .create_task_with(&project, "after", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    assert!(after
        .kernel_config()
        .home
        .as_ref()
        .unwrap()
        .check()
        .is_some());
    std::fs::hard_link(home.join(".ssh/id_ed25519"), home.join("lab/session")).unwrap();
    let mut before = harness
        .create_task_with(&project, "before", "HEAD", PermissionMode::Auto, None)
        .unwrap();
    // Keep the protected paths to check future grants, even with the home hidden.
    for task in [&before, &after] {
        assert!(task
            .kernel_config()
            .home
            .as_ref()
            .unwrap()
            .check()
            .is_none());
    }
    let context = before
        .project_context(orcharness_kernel::harness::RulesFor::Codex)
        .unwrap();
    assert!(
        context.contains("hides the user's home directory"),
        "{context}"
    );
    for task in [&mut after, &mut before] {
        let outcome = cell(&harness, task, &code);
        let value = hidden_is_refused(outcome["value"].as_str().unwrap_or_default());
        assert_eq!(value, "('PermissionError', False)", "{outcome}");
    }
    harness.close_task(after).unwrap();
    harness.close_task(before).unwrap();
}

/// A folder under the user's profile, where a sandboxed git cannot `stat` the
/// parents: hence `tempfile::tempdir`, and not this file's `tempdir`.
#[test]
fn git_answers_in_a_folder_task_whose_parents_are_out_of_reach() {
    if python().is_none() {
        return;
    }
    let data = tempdir();
    let parent = tempfile::tempdir().unwrap();
    let folder = parent.path().join("dossier");
    std::fs::create_dir(&folder).unwrap();
    let harness = harness(
        data.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = harness
        .create_task_in_folder(&folder, "dossier-git")
        .unwrap();
    let code = "import subprocess\nsubprocess.run(['git', 'status', '--short'], capture_output=True, text=True).stderr";
    let outcome = cell(&harness, &mut task, code);
    let stderr = outcome["value"].as_str().unwrap();
    assert!(stderr.contains("not a git repository"), "{stderr}");
    assert!(!stderr.contains("failed to stat"), "{stderr}");
}

#[cfg(unix)]
#[test]
fn the_kernel_cannot_resolve_names_send_udp_or_reach_unix_sockets() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    // Listeners the kernel could reach if the sandbox let it: a unix socket in a
    // path it may read and write (like an ssh-agent socket whose path leaked),
    // and a local UDP port.
    let agent_path = env.worktree.join("agent.sock");
    let agent = std::os::unix::net::UnixListener::bind(&agent_path).unwrap();
    agent.set_nonblocking(true).unwrap();
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_nonblocking(true).unwrap();
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let code = format!(
        r#"
import os, socket
results = {{}}
def attempt(name, action):
    try:
        action()
        results[name] = "ok"
    except Exception as e:
        results[name] = type(e).__name__
attempt("dns", lambda: socket.getaddrinfo("example.com", 443))
attempt("udp", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", ("127.0.0.1", {port})))
attempt("unix", lambda: socket.socket(socket.AF_UNIX).connect({agent:?}))
results["ssh_agent_env"] = "SSH_AUTH_SOCK" in os.environ
sorted(results.items())
"#,
        port = udp.local_addr().unwrap().port(),
        agent = agent_path.to_string_lossy(),
    );
    let outcome = kernel.exec(&code, &mut Recorder::default()).unwrap();
    assert_eq!(outcome.status, Outcome::Ok, "{:?}", outcome.error);
    assert_eq!(
        outcome.value.as_deref(),
        Some("[('dns', 'gaierror'), ('ssh_agent_env', False), ('udp', 'PermissionError'), ('unix', 'PermissionError')]")
    );
    assert!(
        agent.accept().is_err(),
        "a unix connection reached the listener"
    );
    assert!(
        udp.recv(&mut [0u8; 8]).is_err(),
        "a datagram left the sandbox"
    );
}

/// Windows has no unix-socket family in Python: names and local datagrams only.
#[cfg(windows)]
#[test]
fn the_kernel_cannot_resolve_names_or_send_udp() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.set_read_timeout(Some(Duration::from_millis(500)))
        .unwrap();
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let code = format!(
        r#"
import socket
results = {{}}
def attempt(name, action):
    try:
        action()
        results[name] = "ok"
    except Exception as e:
        results[name] = type(e).__name__
attempt("dns", lambda: socket.getaddrinfo("example.com", 443))
attempt("udp", lambda: socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", ("127.0.0.1", {port})))
sorted(results.items())
"#,
        port = udp.local_addr().unwrap().port(),
    );
    let outcome = kernel.exec(&code, &mut Recorder::default()).unwrap();
    assert_eq!(outcome.status, Outcome::Ok, "{:?}", outcome.error);
    let value = outcome.value.unwrap();
    assert!(value.contains("('dns', 'gaierror')"), "{value}");
    assert!(
        udp.recv(&mut [0u8; 8]).is_err(),
        "a datagram left the sandbox: {value}"
    );
}

#[cfg(unix)]
fn process_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

#[cfg(unix)]
fn kill_process(pid: i32) {
    unsafe { libc::kill(pid, libc::SIGKILL) };
}

#[cfg(windows)]
fn process_alive(pid: i32) -> bool {
    let output = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
}

#[cfg(windows)]
fn kill_process(pid: i32) {
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", &pid.to_string()])
        .output();
}

#[test]
fn killing_the_harness_kills_what_the_cells_started() {
    if python().is_none() {
        return;
    }
    use std::io::{BufRead, BufReader};
    let dir = tempdir();
    let repo = repo(dir.path());
    // The child says it lives by touching a file of the worktree: its pid means
    // nothing outside the PID namespace of the Linux sandbox. It also stops on
    // its own after a minute, so that a failure leaves nothing running for long.
    let cell = "import subprocess, sys, time\n\
                beat = 'import pathlib, time\\nend = time.time() + 60\\nwhile time.time() < end:\\n    pathlib.Path(\"alive\").touch()\\n    time.sleep(0.05)'\n\
                p = subprocess.Popen([sys.executable, '-c', beat])\n\
                print('CHILD', p.pid, flush=True)\n\
                time.sleep(120)";
    let mut harness = Command::new(env!("CARGO_BIN_EXE_orcharness-kernel"))
        .args(["demo", repo.to_str().unwrap(), cell, "--yes", "--data"])
        .arg(dir.path().join("data"))
        .env("NO_COLOR", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let stdout = harness.stdout.take().unwrap();
    let child: i32 = BufReader::new(stdout)
        .lines()
        .map_while(Result::ok)
        .find_map(|line| line.trim().strip_prefix("CHILD ")?.trim().parse().ok())
        .expect("the cell printed the pid of its child");
    let worktrees = dir.path().join("data/worktrees");
    let beat = || -> Option<PathBuf> {
        std::fs::read_dir(&worktrees)
            .ok()?
            .flatten()
            .map(|entry| entry.path().join("alive"))
            .find(|path| path.exists())
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while beat().is_none() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    let beat_file = beat().expect("the cell's child never touched its file");

    // kill -9: the harness gets no chance to clean up; fd 3 of the kernel closes.
    harness.kill().unwrap();
    harness.wait().unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let survived = loop {
        let _ = std::fs::remove_file(&beat_file);
        std::thread::sleep(Duration::from_millis(300));
        if !beat_file.exists() {
            break false;
        }
        if std::time::Instant::now() > deadline {
            break true;
        }
    };
    // Outside Linux the pid is the real one: do not leave it running.
    if survived && !cfg!(target_os = "linux") && process_alive(child) {
        kill_process(child);
    }
    assert!(!survived, "the cell's child outlived the harness");
}

#[test]
fn a_module_of_the_worktree_imports_like_python_started_there() {
    let Some(python) = python() else { return };
    let env = sandbox(python, Duration::from_secs(20));
    std::fs::write(env.worktree.join("navigation.py"), "LEGS = 3\n").unwrap();
    let mut kernel = KernelSupervisor::new(env.config.clone());
    kernel.ensure_started().unwrap();
    let mut out = Recorder::default();
    let result = kernel
        .exec(
            "import navigation, json\n(navigation.LEGS, json.dumps(1))",
            &mut out,
        )
        .unwrap();
    assert_eq!(result.status, Outcome::Ok, "{:?}", result.error);
    assert_eq!(result.value.as_deref(), Some("(3, '1')"));
}

#[test]
fn running_the_tests_leaves_no_bytecode_in_the_worktree() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "bytecode", "HEAD").unwrap();
    // Imported by the kernel itself and by a test run it starts.
    let outcome = cell(
        &harness,
        &mut task,
        "open('calc.py', 'w').write('def f():\\n    return 1\\n')\n\
         import calc, subprocess, sys\n\
         subprocess.run([sys.executable, '-c', 'import calc'], check=True)\n\
         import os\n\
         sorted(os.listdir('.'))",
    );
    assert!(
        !outcome["value"]
            .as_str()
            .unwrap_or_default()
            .contains("__pycache__"),
        "{outcome}"
    );
    assert!(!task.worktree.path.join("__pycache__").exists());
    harness.close_task(task).unwrap();
}

/// A cell's output past what the model reads is kept whole by the kernel, in its
/// scratch directory: the result names the file and a later cell reads it back.
// Host-side retention uses Unix directory descriptors.
#[cfg(not(windows))]
#[test]
fn a_cut_output_is_kept_whole_for_a_later_cell() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = crate::support::harness_with_flags(
        dir.path(),
        &["kernel.keep_outputs"],
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "sortie-gardee", "HEAD").unwrap();
    // About 1 MB, under the kernel's 1 MiB cap: the harness sees all of it too.
    let print = "for i in range(1000):\n    print(f'{i:04d} ' + 'x' * 1000)";
    let (mut engine, read) = crate::secret_values::Recording::new(&[print]);
    harness.run_turn(&mut task, "Affiche", &mut engine).unwrap();
    let shown = read.lock().unwrap().pop().unwrap();
    assert!(shown.len() < 26 * 1024, "{} bytes shown", shown.len());
    assert!(shown.contains("0000 x"), "{shown}");

    let events = harness.journal().task_events(&task.id).unwrap();
    let kept = events
        .iter()
        .rev()
        .find(|e| e.kind == "kernel.result")
        .unwrap()
        .payload["outcome"]["keptOutput"]
        .clone();
    let expected_bytes = 1000 * 1006;
    assert_eq!(kept["bytes"], expected_bytes, "{kept}");
    assert_eq!(kept["status"], "kept", "{kept}");
    let modifiable = orcharness_kernel::permissions::Confinement::current()
        != Some(orcharness_kernel::permissions::Confinement::Sandbox);
    assert_eq!(kept["modifiable"], modifiable, "{kept}");
    assert_eq!(
        shown.contains("This file is writable in the current environment."),
        modifiable,
        "{shown}"
    );
    let path = shown
        .split_once("is saved in ")
        .and_then(|(_, rest)| rest.split_once(": read"))
        .map(|(path, _)| PathBuf::from(path))
        .expect("a kept file");
    assert!(path.is_absolute(), "{}", path.display());
    assert_eq!(path.to_str().unwrap(), kept["path"]);
    assert!(
        path.ends_with("sortie-gardee/outputs/1.txt"),
        "{}",
        path.display()
    );
    assert!(!path.starts_with(&task.worktree.path), "{}", path.display());

    let check = format!(
        "expected = ''.join(f'{{i:04d}} ' + 'x' * 1000 + '\\n' for i in range(1000))\n\
         text = open({path:?}, encoding='utf-8').read()\n\
         (text == expected, len(text))",
        path = path.to_str().unwrap()
    );
    let outcome = cell(&harness, &mut task, &check);
    assert_eq!(
        outcome["value"],
        format!("(True, {expected_bytes})"),
        "{outcome}"
    );
    let replace = format!(
        "open({path:?}, 'w').write('replaced')",
        path = path.to_str().unwrap()
    );
    let replacement = cell(&harness, &mut task, &replace);
    if modifiable {
        assert_eq!(replacement["status"], "ok", "{replacement}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "replaced");
    } else {
        assert_eq!(replacement["status"], "error", "{replacement}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            expected_bytes as u64
        );
    }
    // Neither in the worktree nor in its diff.
    let status = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=all"])
        .current_dir(&task.worktree.path)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&status.stdout), "");
    harness.close_task(task).unwrap();
}

#[cfg(unix)]
#[test]
fn full_access_marks_retained_output_modifiable_and_a_lost_kernel_keeps_no_file() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = crate::support::harness_with_flags(
        dir.path(),
        &["kernel.keep_outputs"],
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "full-output", "HEAD").unwrap();
    harness.set_mode(&mut task, PermissionMode::Full).unwrap();
    let (mut engine, read) = crate::secret_values::Recording::new(&["print('x' * 40_000)"]);
    harness.run_turn(&mut task, "Affiche", &mut engine).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    let kept = &events
        .iter()
        .rev()
        .find(|event| event.kind == "kernel.result")
        .unwrap()
        .payload["outcome"]["keptOutput"];
    assert_eq!(kept["status"], "kept", "{kept}");
    assert_eq!(kept["modifiable"], true, "{kept}");
    let path = kept["path"].as_str().unwrap();
    let shown = read.lock().unwrap().pop().unwrap();
    assert!(
        shown.contains(&format!("is saved in {path}: read")),
        "{shown}"
    );
    assert!(
        shown.ends_with("This file is writable in the current environment."),
        "{shown}"
    );
    let replace = format!("open({path:?}, 'w').write('replaced')");
    assert_eq!(cell(&harness, &mut task, &replace)["status"], "ok");
    assert_eq!(std::fs::read_to_string(path).unwrap(), "replaced");

    let crash = "import os\nprint('y' * 40_000, flush=True)\norcharness.info()\nos._exit(9)";
    let outcome = cell(&harness, &mut task, crash);
    assert_eq!(outcome["status"], "crashed", "{outcome}");
    assert!(outcome.get("keptOutput").is_none(), "{outcome}");
    let outputs = PathBuf::from(path);
    assert_eq!(
        std::fs::read_dir(outputs.parent().unwrap())
            .unwrap()
            .count(),
        1
    );
    let legacy = dir.path().join("data/scratch/full-output/home/outputs");
    assert!(!legacy.exists());
    harness.close_task(task).unwrap();

    // Both names match the legacy layout, including an unpublished staging file.
    std::fs::create_dir(&legacy).unwrap();
    std::fs::write(legacy.join("1.txt"), "legacy output").unwrap();
    std::fs::write(legacy.join("2.part"), "legacy staging output").unwrap();
    let mut task = harness.reopen_task("full-output").unwrap().task;
    let outcome = cell(&harness, &mut task, "print('z' * 40_000)");
    let path = PathBuf::from(outcome["keptOutput"]["path"].as_str().unwrap());
    assert_eq!(path, outputs.with_file_name("2.txt"));
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        format!("{}\n", "z".repeat(40_000))
    );
    assert_eq!(
        std::fs::read_to_string(legacy.join("1.txt")).unwrap(),
        "legacy output"
    );
    assert_eq!(
        std::fs::read_to_string(legacy.join("2.part")).unwrap(),
        "legacy staging output"
    );
    harness.close_task(task).unwrap();
}

/// A script of an earlier version still calls a removed kernel method: it is refused as
/// unknown, and the journal keeps only the size of what it passed, never the data.
#[test]
fn a_removed_host_method_is_refused_without_its_data_in_the_journal() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let mut task = harness.create_task(&repo, "removed", "HEAD").unwrap();
    for method in ["rlm.state_save", "rlm.llm_query"] {
        let outcome = cell(
            &harness,
            &mut task,
            // Built in the cell: its code, journaled as the tool's input, never holds it.
            &format!(
                "orcharness.call('{method}', name='n', value='-'.join(['business', 'data', '7f3a']))"
            ),
        );
        assert!(
            outcome["error"]
                .as_str()
                .unwrap()
                .contains("unknown host method"),
            "{outcome}"
        );
    }
    let events = harness.journal().task_events("removed").unwrap();
    let calls: Vec<_> = events.iter().filter(|e| e.kind == "host.call").collect();
    assert_eq!(calls.len(), 2);
    for event in events {
        assert!(
            !event.payload.to_string().contains("business-data-7f3a"),
            "{} {}",
            event.kind,
            event.payload
        );
    }
    harness.close_task(task).unwrap();
}

/// A folder that holds orcharness's data (the accounts' logins in it) is never
/// granted to a sandboxed kernel: refused before anything of the task exists (no
/// history, no mark, nothing journaled), so the same task starts once the data moved.
#[test]
fn a_task_in_a_folder_holding_the_data_directory_is_refused() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let data = dir.path().join("data");
    let harness = harness(
        dir.path(),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    );
    let error = harness
        .create_task_in_folder(dir.path(), "around-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert!(harness
        .journal()
        .task_events("around-1")
        .unwrap()
        .is_empty());
    for left in ["repos", "worked-folders", "scratch/around-1"] {
        assert!(!data.join(left).exists(), "{left} created");
    }
    drop(harness);

    let elsewhere = tempdir();
    std::fs::rename(&data, elsewhere.path().join("data")).unwrap();
    let harness = Harness::open(
        HarnessConfig::new(elsewhere.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let task = harness
        .create_task_in_folder(dir.path(), "around-1")
        .unwrap();
    harness.close_task(task).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn a_symlinked_xdg_data_parent_never_opens_the_real_storage_in_a_task() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let real = dir.path().join("storage");
    let alias = dir.path().join("share");
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let harness = Harness::open(
        HarnessConfig::new(alias.join("orcharness")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    for (name, folder) in [("real", &real), ("alias", &alias)] {
        let error = harness
            .create_task_in_folder(folder, name)
            .map(drop)
            .unwrap_err();
        assert!(error.to_string().contains("orcharness's data"), "{error}");
        assert!(harness.journal().task_events(name).unwrap().is_empty());
    }
}

/// Beneath or around the data directory, both ways: a repository whose `.git` holds the
/// data is refused (its worktree's kernel would read that `.git`), and so is an account's
/// folder under the data taken as a task's folder. Nothing of either task is created.
#[test]
fn a_kernel_is_granted_nothing_around_the_data_nor_an_account_folder_in_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let data = repo.join(".git/orcharness");
    let harness = Harness::open(
        HarnessConfig::new(&data),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let error = harness
        .create_task(&repo, "inside-1", "main")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert!(!data.join("worktrees/inside-1").exists());

    let account = data.join("codex-home");
    std::fs::create_dir_all(&account).unwrap();
    let error = harness
        .create_task_in_folder(&account, "account-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside this session's folders"), "{error}");
    assert!(harness
        .journal()
        .task_events("account-1")
        .unwrap()
        .is_empty());
}

/// A task started in full access with `engine.sandbox` off in a folder holding the data
/// (nothing confined reads it) cannot then confine its kernel there: the switch is refused and the
/// mode stays.
#[test]
fn a_kernel_never_becomes_confined_in_a_folder_holding_the_data_directory() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    // Nothing confined at the start: a full-access kernel and no engine profile.
    let harness = with_flags(dir.path(), &["engine.sandbox=off"]);
    let mut task = harness
        .create_task_in_folder_with(dir.path(), "full-1", PermissionMode::Full, None)
        .unwrap();
    let error = harness
        .set_mode(&mut task, PermissionMode::Plan)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert_eq!(task.mode(), PermissionMode::Full);
    harness.close_task(task).unwrap();
}

fn with_flags(dir: &std::path::Path, flags: &[&str]) -> Harness {
    crate::support::harness_with_flags(dir, flags, Arc::new(Collect::default()))
}

/// Full access asked, but its engine confined (`engine.sandbox`, on by default): the
/// folder holding the data is refused before anything of the task is written.
#[test]
fn a_full_access_task_whose_engine_is_confined_is_refused_before_anything_is_written() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = with_flags(dir.path(), &[]);
    let error = harness
        .create_task_in_folder_with(dir.path(), "full-early", PermissionMode::Full, None)
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert!(harness
        .journal()
        .task_events("full-early")
        .unwrap()
        .is_empty());
    assert!(!dir.path().join("data/repos").exists());
}

/// A task made with nothing confined (full access, `engine.sandbox` off), its `.git`
/// around the data, as a former build allowed: once its engine is confined, neither
/// its fork nor its reopening writes anything before being refused.
#[test]
fn a_fork_or_a_reopening_around_the_data_is_refused_before_anything_is_written() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let data = repo.join(".git/orcharness");
    let open = |flags: &[&str]| {
        let mut config = HarnessConfig::new(&data);
        let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
        config.flags = orcharness_kernel::flags::Flags::load(&data, None, &flags).unwrap();
        Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(Collect::default()),
        )
        .unwrap()
    };
    let harness = open(&["engine.sandbox=off"]);
    let mut task = harness
        .create_task_with(&repo, "old-1", "main", PermissionMode::Full, None)
        .unwrap();
    cell(&harness, &mut task, "open('a.txt', 'w').write('a')");
    harness.close_task(task).unwrap();
    drop(harness);

    let harness = open(&[]);
    let error = harness
        .fork_task("old-1", "1", "fork-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert!(harness.journal().task_events("fork-1").unwrap().is_empty());
    assert!(!data.join("worktrees/fork-1").exists());
    let reopened = |harness: &Harness| {
        harness
            .journal()
            .task_events("old-1")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "task.reopened")
            .count()
    };
    let before = reopened(&harness);
    let error = harness
        .reopen_task("old-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("orcharness's data"), "{error}");
    assert_eq!(reopened(&harness), before);
}

/// `worktrees` a link to an account's folder in the data: the worktree to come is
/// judged where the link leads, and refused before git makes it there.
#[cfg(unix)]
#[test]
fn a_worktree_to_come_is_judged_where_it_will_be() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let data = dir.path().join("data");
    let account = data.join("codex-home");
    std::fs::create_dir_all(&account).unwrap();
    std::os::unix::fs::symlink(&account, data.join("worktrees")).unwrap();
    let harness = with_flags(dir.path(), &[]);
    let error = harness
        .create_task(&repo, "linked-1", "main")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside this session's folders"), "{error}");
    assert!(harness
        .journal()
        .task_events("linked-1")
        .unwrap()
        .is_empty());
    assert!(!account.join("linked-1").exists());
}

/// An account's folder under the data is never a task's folder, even with nothing
/// confined (full access, `engine.sandbox` off): its sub-agents and reviewer would
/// inherit it, and the kernel itself would work in a login.
#[test]
fn an_account_folder_is_never_a_task_folder_even_unconfined() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = with_flags(dir.path(), &["engine.sandbox=off"]);
    let account = dir.path().join("data/codex-home");
    std::fs::create_dir_all(&account).unwrap();
    let error = harness
        .create_task_in_folder_with(&account, "account-full", PermissionMode::Full, None)
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside this session's folders"), "{error}");
    assert!(harness
        .journal()
        .task_events("account-full")
        .unwrap()
        .is_empty());
}

/// `<data>/runs` holds the bench's prepared case repositories: their `.git` may be a
/// task's Git dir, but nothing under `runs` is ever a task's folder.
#[test]
fn a_run_repository_is_a_git_dir_place_never_a_task_folder() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = with_flags(dir.path(), &[]);
    let run = dir.path().join("data/runs/case-1");
    let repo = repo(&run);
    let resolve = |p: &std::path::Path| orcharness_kernel::sandbox::resolve_existing(p).unwrap();
    let mut task = harness.create_task(&repo, "run-1", "main").unwrap();
    assert!(resolve(&task.worktree.path).starts_with(resolve(&dir.path().join("data/worktrees"))));
    // An existing file changed in place: a backend that refuses creating one at the
    // worktree's root (Landlock without user namespaces) still allows it.
    let outcome = cell(
        &harness,
        &mut task,
        "open('data.csv', 'a', newline='').write('Paris,7\\n')",
    );
    assert_eq!(outcome["value"], "8", "{outcome}");
    let common = resolve(&task.worktree.common_dir().unwrap());
    assert_eq!(common, resolve(&repo.join(".git")));
    harness.close_task(task).unwrap();
    // A fork keeps the case repository: same Git dir, its own worktree.
    let fork = harness.fork_task("run-1", "1", "run-fork").unwrap().task;
    assert_eq!(resolve(&fork.worktree.common_dir().unwrap()), common);
    let csv = std::fs::read_to_string(fork.worktree.path.join("data.csv")).unwrap();
    assert!(csv.ends_with("Paris,7\n"), "{csv}");
    harness.close_task(fork).unwrap();

    // A run folder, and a case repository no session works in yet, worked in place.
    let folder = run.join("outside");
    std::fs::create_dir_all(&folder).unwrap();
    let other = crate::support::repo(&dir.path().join("data/runs/case-2"));
    for (folder, id) in [(&folder, "run-folder"), (&other, "run-in-place")] {
        let error = harness
            .create_task_in_folder_with(folder, id, PermissionMode::Full, None)
            .map(drop)
            .unwrap_err()
            .to_string();
        assert!(error.contains("never a task's folder"), "{error}");
        assert!(harness.journal().task_events(id).unwrap().is_empty());
    }
}

/// Under `runs`, only a case repository's own `.git` (`runs/<run>/repo/.git`) is a Git
/// dir: a shallower one would hand the kernel every run, or a whole run with its canary
/// and report. Each shape is a separate Git dir of a project outside the data.
#[test]
fn only_a_case_repository_git_dir_is_accepted_under_runs() {
    if python().is_none() {
        return;
    }
    let try_git_dir = |shape: &str| {
        let dir = tempdir();
        let harness = with_flags(dir.path(), &[]);
        let project = dir.path().join("project");
        let git_dir = dir.path().join("data").join(shape);
        std::fs::create_dir_all(&project).unwrap();
        std::fs::create_dir_all(git_dir.parent().unwrap()).unwrap();
        crate::support::git(
            &project,
            &[
                "init",
                "-q",
                "-b",
                "main",
                "--separate-git-dir",
                git_dir.to_str().unwrap(),
            ],
        );
        std::fs::write(project.join("a.txt"), "a\n").unwrap();
        crate::support::git(&project, &["add", "."]);
        crate::support::git(&project, &["commit", "-q", "-m", "init"]);
        let created = harness.create_task(&project, "shape-1", "main");
        let result = created.map(|task| {
            let common = task.worktree.common_dir().unwrap();
            harness.close_task(task).unwrap();
            common
        });
        (dir, git_dir, result.map_err(|e| e.to_string()))
    };
    for shape in ["runs", "runs/case-1", "runs/case-1/other/.git"] {
        let (_dir, _, result) = try_git_dir(shape);
        let error = result.expect_err(shape);
        assert!(error.contains("never a task's folder"), "{shape}: {error}");
    }
    let (_dir, git_dir, result) = try_git_dir("runs/case-1/repo/.git");
    let common = result.unwrap();
    assert_eq!(
        orcharness_kernel::sandbox::resolve_existing(&common).unwrap(),
        orcharness_kernel::sandbox::resolve_existing(&git_dir).unwrap()
    );
}

/// A repository inside an account's folder: its `.git` is no Git-dir place, even when
/// the task works in its own worktree.
#[test]
fn an_account_folder_is_never_a_task_git_dir() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = with_flags(dir.path(), &["engine.sandbox=off"]);
    let repo = repo(&dir.path().join("data/codex-home"));
    let error = harness
        .create_task_with(&repo, "account-git", "main", PermissionMode::Full, None)
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("never a task's folder"), "{error}");
    assert!(harness
        .journal()
        .task_events("account-git")
        .unwrap()
        .is_empty());
    assert!(!dir.path().join("data/worktrees/account-git").exists());
}

/// `runs` a link to an account's folder: the case repository is judged where the link
/// leads, and refused.
#[cfg(unix)]
#[test]
fn a_runs_link_to_an_account_folder_is_refused() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let data = dir.path().join("data");
    let harness = with_flags(dir.path(), &[]);
    let account = data.join("codex-home");
    std::fs::create_dir_all(&account).unwrap();
    std::os::unix::fs::symlink(&account, data.join("runs")).unwrap();
    let repo = repo(&data.join("runs/case-1"));
    let error = harness
        .create_task(&repo, "linked-run", "main")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("never a task's folder"), "{error}");
    assert!(harness
        .journal()
        .task_events("linked-run")
        .unwrap()
        .is_empty());
    assert!(!data.join("worktrees/linked-run").exists());
}

/// An empty system denied root (`/media` or `/mnt`, never written: the history lives
/// in the data) is refused before its files are copied into a history: the
/// homes, `/tmp` and the rest are checked at creation too, not only at launch.
#[cfg(target_os = "linux")]
#[test]
fn a_system_denied_root_is_refused_before_its_files_are_copied() {
    if python().is_none() {
        return;
    }
    let Some(root) = orcharness_kernel::sandbox::default_denied_roots()
        .into_iter()
        .find(|root| {
            (root == std::path::Path::new("/mnt") || root == std::path::Path::new("/media"))
                // Empty: a mounted volume is never what a regression would copy.
                && std::fs::read_dir(root).is_ok_and(|mut entries| entries.next().is_none())
        })
    else {
        orcharness_kernel::sandbox::testing::skip("neither /media nor /mnt empty here");
        return;
    };
    let dir = tempdir();
    let harness = with_flags(dir.path(), &[]);
    let error = harness
        .create_task_in_folder(&root, "root-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("which the sandbox must refuse"), "{error}");
    assert!(harness.journal().task_events("root-1").unwrap().is_empty());
    assert!(!dir.path().join("data/repos").exists());
}

/// A projectless session forked while `repos` leads elsewhere in the data: refused
/// before its folder is made or its checkpoint exported.
#[cfg(unix)]
#[test]
fn a_projectless_fork_is_refused_before_its_export() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let data = dir.path().join("data");
    let harness = with_flags(dir.path(), &[]);
    let folder = orcharness_kernel::harness::placement::session_folder(&data, "solo-1").unwrap();
    let mut task = harness.create_task_in_folder(&folder, "solo-1").unwrap();
    cell(&harness, &mut task, "open('a.txt', 'w').write('a')");
    harness.close_task(task).unwrap();
    // The histories moved under an account's folder, `repos` a link to them.
    let moved = data.join("codex-home/repos");
    std::fs::create_dir_all(data.join("codex-home")).unwrap();
    std::fs::rename(data.join("repos"), &moved).unwrap();
    std::os::unix::fs::symlink(&moved, data.join("repos")).unwrap();
    let error = harness
        .fork_task("solo-1", "1", "solo-2")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside this session's folders"), "{error}");
    assert!(!data.join("sessions/solo-2").exists());
    assert!(harness.journal().task_events("solo-2").unwrap().is_empty());
}

/// The fork's own history (named after its folder) a link elsewhere in the data, the
/// source's left as it is: refused before the fork's folder is made or exported.
#[cfg(unix)]
#[test]
fn a_projectless_fork_whose_own_history_leads_elsewhere_is_refused_before_its_export() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let data = dir.path().join("data");
    let harness = with_flags(dir.path(), &[]);
    let folder = orcharness_kernel::harness::placement::session_folder(&data, "solo-1").unwrap();
    let mut task = harness.create_task_in_folder(&folder, "solo-1").unwrap();
    cell(&harness, &mut task, "open('a.txt', 'w').write('a')");
    harness.close_task(task).unwrap();
    // Where the fork's history will be: named after its folder, made here for the name.
    let dest = data.join("sessions/solo-2");
    std::fs::create_dir_all(&dest).unwrap();
    let own = orcharness_kernel::harness::folder_history(&data, &dest).unwrap();
    std::fs::remove_dir(&dest).unwrap();
    let elsewhere = data.join("codex-home/history");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &own).unwrap();
    let error = harness
        .fork_task("solo-1", "1", "solo-2")
        .map(drop)
        .unwrap_err()
        .to_string();
    assert!(error.contains("outside this session's folders"), "{error}");
    assert!(!dest.exists());
    assert!(harness.journal().task_events("solo-2").unwrap().is_empty());
}
