//! Memory and CPU caps of a kernel (DEV-ESC-87), on a real kernel in the real
//! sandbox. The caps are low (256 MiB, 1 s) and every cell that goes over is
//! bounded on its own: a cap that failed to hold ends the test, never the machine.
use crate::kernel::{sandbox, Sandbox};
use crate::support::{cell, python, repo, tempdir, Collect};
use orcharness_kernel::kernel::{
    Breach, Cap, ExecHandler, KernelLimits, KernelSupervisor, Outcome,
};
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::protocol::Stream;
use orcharness_kernel::{Harness, HarnessConfig};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

const MIB: u64 = 1024 * 1024;

/// Allocates 16 MiB at a time, every page written, up to 1.5 GiB, then waits:
/// over a 256 MiB cap long before its end.
const GREEDY: &str = "import time\nchunks = []\nfor _ in range(96):\n    chunks.append(b'\\x01' * (16 * 1024 * 1024))\ntime.sleep(10)\nlen(chunks)";

#[derive(Default)]
struct Quiet;

impl ExecHandler for Quiet {
    fn on_output(&mut self, _stream: Stream, _text: &str) {}
    fn on_host_call(&mut self, _method: &str, _params: &Value) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

fn capped(limits: KernelLimits, timeout: Duration) -> Option<(KernelSupervisor, Sandbox)> {
    let python = python()?;
    let mut env = sandbox(python, timeout);
    env.config.limits = limits;
    Some((KernelSupervisor::new(env.config.clone()), env))
}

/// Where the system refuses the allocation (a Windows job), the kernel lives
/// on; elsewhere it is stopped.
const KEPT_ON_MEMORY: bool = cfg!(windows);

#[test]
fn a_cell_over_the_memory_cap_fails_with_its_reason_and_the_kernel_goes_on() {
    let limits = KernelLimits {
        memory: Some(256 * MIB),
        cell_cpu: None,
    };
    let Some((mut kernel, _env)) = capped(limits, Duration::from_secs(30)) else {
        return;
    };
    let start = kernel.ensure_started().unwrap().unwrap();
    assert_eq!(start.limits.memory_bytes, Some(256 * MIB));
    eprintln!("caps held: {:?}", start.limits);
    let held_by = start.limits.held_by.expect("caps held");
    let expected: &[&str] = if cfg!(windows) {
        &["job"]
    } else if cfg!(target_os = "linux") {
        &["cgroup", "watch"]
    } else {
        &["watch"]
    };
    assert!(expected.contains(&held_by), "{held_by}");
    // Four times over: stopping a kernel for its cap is not a crash, the
    // restart budget (three) never refuses it.
    for round in 0..4 {
        kernel.ensure_started().unwrap();
        kernel.exec("kept = 'oui'", &mut Quiet).unwrap();
        let started = Instant::now();
        let over = kernel.exec(GREEDY, &mut Quiet).unwrap();
        assert_eq!(over.status, Outcome::MemoryLimit, "round {round}: {over:?}");
        eprintln!(
            "memory cap, pass {round}: {:?} in {:?}",
            over.limit,
            started.elapsed()
        );
        assert!(started.elapsed() < Duration::from_secs(8), "{over:?}");
        let Some(Breach::Memory {
            limit_bytes,
            used_bytes,
        }) = over.limit
        else {
            panic!("{over:?}");
        };
        assert_eq!(limit_bytes, 256 * MIB);
        assert!(used_bytes >= limit_bytes || KEPT_ON_MEMORY, "{over:?}");
        let error = over.error.unwrap();
        assert!(
            error.contains("Memory limit reached") && error.contains("256 MiB"),
            "{error}"
        );
        assert!(error.contains("chunksize="), "{error}");
        let restart = kernel.ensure_started().unwrap();
        if KEPT_ON_MEMORY {
            assert!(
                restart.is_none() && error.contains("kept its state"),
                "{error}"
            );
        } else {
            let restart = restart.expect("a new kernel");
            assert!(restart.state_lost);
            assert!(
                matches!(restart.stopped_for, Some(Breach::Memory { .. })),
                "{restart:?}"
            );
        }
        let after = kernel.exec("1 + 1", &mut Quiet).unwrap();
        assert_eq!(after.value.as_deref(), Some("2"), "{after:?}");
    }
}

/// A process a cell left running keeps growing after the cell: the kernel is
/// stopped between cells, and the next cell runs on a new one that says why.
/// Not on Windows: there the job refuses the child's allocation itself, and
/// nothing is stopped.
#[cfg(not(windows))]
#[test]
fn a_process_growing_between_cells_stops_the_kernel_and_the_restart_says_why() {
    let limits = KernelLimits {
        memory: Some(256 * MIB),
        cell_cpu: None,
    };
    let Some((mut kernel, _env)) = capped(limits, Duration::from_secs(30)) else {
        return;
    };
    kernel.ensure_started().unwrap();
    let left = kernel
        .exec(
            "import subprocess, sys\ngrow = 'import time\\ntime.sleep(0.3)\\nx = bytearray(b\"\\\\x01\") * (1024 * 1024 * 1024)\\ntime.sleep(10)'\nchild = subprocess.Popen([sys.executable, '-c', grow])\n'parti'",
            &mut Quiet,
        )
        .unwrap();
    assert_eq!(left.value.as_deref(), Some("'parti'"), "{left:?}");
    let waited = Instant::now();
    let restart = loop {
        if let Some(start) = kernel.ensure_started().unwrap() {
            break start;
        }
        assert!(waited.elapsed() < Duration::from_secs(8), "never stopped");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(restart.state_lost);
    assert!(
        matches!(restart.stopped_for, Some(Breach::Memory { limit_bytes, .. }) if limit_bytes == 256 * MIB),
        "{restart:?}"
    );
    let notice = restart.notice.unwrap_or_default();
    assert!(
        notice.contains("after the previous cell") && notice.contains("256 MiB"),
        "{notice}"
    );
    let after = kernel.exec("1 + 1", &mut Quiet).unwrap();
    assert_eq!(after.value.as_deref(), Some("2"), "{after:?}");
}

// The Windows job's CPU accounting is not validated yet: the kernel is lost at the first
// breach instead of being interrupted (docs/agents/kernel-limits.md).
#[cfg(not(windows))]
#[test]
fn a_cell_over_its_cpu_time_is_interrupted_then_the_kernel_stopped_if_it_insists() {
    let limits = KernelLimits {
        memory: None,
        cell_cpu: Some(Duration::from_secs(1)),
    };
    let Some((mut kernel, _env)) = capped(limits, Duration::from_secs(30)) else {
        return;
    };
    let start = kernel.ensure_started().unwrap().unwrap();
    assert_eq!(start.limits.cell_cpu_ms, Some(1000));
    kernel.exec("kept = 'oui'", &mut Quiet).unwrap();

    // Long before the 30 s of the wall clock.
    let started = Instant::now();
    let busy = kernel.exec("while True:\n    pass", &mut Quiet).unwrap();
    assert_eq!(busy.status, Outcome::CpuLimit, "{busy:?}");
    assert!(started.elapsed() < Duration::from_secs(10), "{busy:?}");
    let error = busy.error.unwrap();
    assert!(
        error.contains("CPU time limit reached")
            && error.contains("1.0 s")
            && error.contains("kept its state"),
        "{error}"
    );
    assert!(matches!(
        busy.limit,
        Some(Breach::Cpu { limit_ms: 1000, .. })
    ));
    assert_eq!(
        kernel.exec("kept", &mut Quiet).unwrap().value.as_deref(),
        Some("'oui'")
    );

    // Every process of the kernel counts: two children busy for 5 s each go
    // over in about half a second of wall clock.
    let started = Instant::now();
    let children = kernel
        .exec(
            "import subprocess, sys\nbusy = 'import time\\nend = time.time() + 5\\nwhile time.time() < end:\\n    pass'\nprocs = [subprocess.Popen([sys.executable, '-c', busy]) for _ in range(2)]\nfor p in procs:\n    p.wait()",
            &mut Quiet,
        )
        .unwrap();
    assert_eq!(children.status, Outcome::CpuLimit, "{children:?}");
    assert!(started.elapsed() < Duration::from_secs(4), "{children:?}");

    // A cell that swallows the interrupt: stopped, and the restart says why.
    let stubborn = "while True:\n    try:\n        while True:\n            pass\n    except KeyboardInterrupt:\n        pass";
    let stopped = kernel.exec(stubborn, &mut Quiet).unwrap();
    assert_eq!(stopped.status, Outcome::CpuLimit, "{stopped:?}");
    assert!(stopped.error.unwrap().contains("are gone"));
    let restart = kernel.ensure_started().unwrap().unwrap();
    assert!(restart.state_lost);
    assert!(matches!(restart.stopped_for, Some(Breach::Cpu { .. })));
    assert_eq!(
        kernel.exec("1 + 1", &mut Quiet).unwrap().value.as_deref(),
        Some("2")
    );
}

/// The defaults of this machine leave an ordinary cell alone, pandas included
/// when the interpreter has it.
#[test]
fn an_ordinary_cell_passes_under_the_default_caps() {
    let limits = KernelLimits::resolve(Cap::Default, Cap::Default, Duration::from_secs(60), false);
    let Some((mut kernel, _env)) = capped(limits, Duration::from_secs(60)) else {
        return;
    };
    kernel.ensure_started().unwrap();
    let code = "total = sum(i * i for i in range(2_000_000))\ntry:\n    import pandas as pd\n    frame = pd.DataFrame({'ville': ['Lyon', 'Nantes'] * 50_000, 'ventes': range(100_000)})\n    shown = int(frame.groupby('ville')['ventes'].sum().sum())\nexcept ImportError:\n    shown = 'sans pandas'\n(total > 0, shown)";
    let outcome = kernel.exec(code, &mut Quiet).unwrap();
    assert_eq!(outcome.status, Outcome::Ok, "{outcome:?}");
    assert!(outcome.limit.is_none());
    eprintln!("ordinary cell under the default caps: {outcome:?}");
}

/// Through the harness: the caps are journaled when the task is created and
/// when its kernel starts, the cell's result says which cap and what it is,
/// and the next cell runs on a new kernel.
#[test]
fn the_journal_and_the_model_get_the_cap_and_the_task_goes_on() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.kernel_memory = Cap::Set(256 * MIB);
    config.cell_cpu = Cap::Off;
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness.create_task(&repo, "plafonds", "HEAD").unwrap();
    let outcome = cell(&harness, &mut task, GREEDY);
    assert_eq!(outcome["status"], "memory_limit", "{outcome}");
    assert_eq!(outcome["limit"]["kind"], "memory", "{outcome}");
    assert_eq!(outcome["limit"]["limitBytes"], 256 * MIB, "{outcome}");
    assert!(
        outcome["error"]
            .as_str()
            .is_some_and(|e| e.contains("256 MiB")),
        "{outcome}"
    );
    let next = cell(&harness, &mut task, "1 + 1");
    assert_eq!(next["value"], "2", "{next}");

    let events = harness.journal().task_events("plafonds").unwrap();
    let created = &events[0].payload;
    assert_eq!(created["kernelLimits"]["memoryBytes"], 256 * MIB);
    assert_eq!(created["kernelLimits"]["cellCpuMs"], Value::Null);
    let starts: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == "kernel.started")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(starts[0]["limits"]["memoryBytes"], 256 * MIB, "{starts:?}");
    assert!(starts[0]["limits"]["heldBy"].is_string(), "{starts:?}");
    if !KEPT_ON_MEMORY {
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert_eq!(starts[1]["stateLost"], true);
        assert_eq!(starts[1]["stoppedFor"]["kind"], "memory", "{starts:?}");
    }
    harness.close_task(task).unwrap();
}

/// Seeks to the actual inherited size limit, then tries to write one byte.
/// Seeking does not allocate data blocks; the test never writes more than one byte.
#[cfg(target_os = "linux")]
#[test]
fn the_confined_kernel_reports_the_file_and_process_caps() {
    assert!(
        python().is_some(),
        "the fixture requires real sandboxed Python"
    );
    let dir = tempdir();
    let root = repo(dir.path());
    let harness = Harness::open(
        HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let mut task = harness
        .create_task(&root, "rlimit-fixture", "HEAD")
        .unwrap();
    let outcome = cell(
        &harness,
        &mut task,
        r#"
import os, resource
maximum, hard = resource.getrlimit(resource.RLIMIT_FSIZE)
assert maximum == hard == 1024**3
with open('bounded-output', 'wb', buffering=0) as file:
    os.lseek(file.fileno(), maximum, os.SEEK_SET)
    file.write(b'x')
"#,
    );
    assert_eq!(outcome["status"], "error", "{outcome}");
    let error = outcome["error"].as_str().unwrap();
    assert!(
        error.contains("File too large") && error.contains("File size limit:"),
        "{error}"
    );
    let events = harness.journal().task_events("rlimit-fixture").unwrap();
    let start = &events
        .iter()
        .find(|e| e.kind == "kernel.started")
        .unwrap()
        .payload["limits"];
    assert_eq!(start["fileBytes"], 1024 * MIB);
    let held = start["processHeldBy"].as_str().unwrap();
    match held {
        // Beyond what the user already runs, this test among it.
        "uid" => assert!(start["processTasks"].as_u64().unwrap() > 1024, "{start}"),
        "cgroup" => assert_eq!(start["processTasks"], 512),
        other => panic!("unexpected process limit holder: {other}"),
    }
    eprintln!("kernel file and process caps: {}", start);
    let job = cell(
        &harness,
        &mut task,
        r#"
import signal, sys
command = """import os, resource, signal
signal.signal(signal.SIGXFSZ, signal.SIG_DFL)
maximum, hard = resource.getrlimit(resource.RLIMIT_FSIZE)
assert maximum == hard == 1024**3
with open('bounded-job-output', 'wb', buffering=0) as file:
    os.lseek(file.fileno(), maximum, os.SEEK_SET)
    file.write(b'x')
"""
handle = orcharness.run([sys.executable, "-c", command], timeout=15)
result = handle.wait(10)
assert result["exitCode"] == -signal.SIGXFSZ, result
assert "File size limit:" in handle.tail()["text"]
os.stat('bounded-output').st_size, os.stat('bounded-job-output').st_size
"#,
    );
    assert_eq!(job["status"], "ok", "{job}");
    assert_eq!(job["value"], "(0, 0)");
    harness.close_task(task).unwrap();
}
