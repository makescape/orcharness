use crate::support::{cell, harness_with_flags, python, repo, tempdir, Collect};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::permissions::PermissionMode;
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn jobs_are_on_by_default_write_the_worktree_and_keep_their_own_scratch() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    // No flag: `kernel.jobs` is on by default.
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "job", "HEAD").unwrap();
    let started = cell(
        &h,
        &mut t,
        r#"
# Keep the job alive until its wait cell, even when starting a turn is slow.
job = orcharness.start_job(['/bin/sh', '-c', 'i=0; until test -f wait-ready; do i=$((i+1)); test "$i" -lt 400 || exit 1; sleep 0.05; done; echo written > made.txt; echo marker > "$ORCHARNESS_KERNEL_JOB_SCRATCH/output"; cat "$ORCHARNESS_KERNEL_JOB_SCRATCH/output"'])
job.id
"#,
    );
    assert_eq!(started["value"], "'1-1'");
    let done = cell(&h, &mut t, "open('wait-ready', 'w').close()\njob.wait(10)");
    assert!(
        done["value"].as_str().unwrap().contains("succeeded"),
        "{done}"
    );
    let tail = cell(&h, &mut t, "job.output()");
    assert!(tail["value"].as_str().unwrap().contains("marker"), "{tail}");
    // The task kernel's profile: the worktree is writable, as it is to a cell.
    assert_eq!(
        std::fs::read_to_string(t.worktree.path.join("made.txt")).unwrap(),
        "written\n"
    );
    let events = h.journal().task_events(&t.id).unwrap();
    // The wait told its end: no notice after the cell, none at a turn.
    assert!(!events
        .iter()
        .any(|event| event.kind == "kernel.jobs_noticed"));
    assert!(!events
        .iter()
        .any(|event| event.kind == "turn.started" && event.payload.get("rlmJobs").is_some()));
    // The change is traced like any change a cell made.
    assert!(events.iter().any(|event| event.kind == "kernel.files"
        && event.payload["changes"].to_string().contains("made.txt")));
    let started = events
        .iter()
        .find(|event| event.kind == "kernel.job_started")
        .unwrap();
    assert!(started.payload["command"]
        .as_str()
        .unwrap()
        .starts_with("/bin/sh -c i=0; until test -f wait-ready;"));
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_finished_command_returns_while_a_descendant_still_holds_its_pipe() {
    let Some(_) = python() else { return };
    let dir = tempdir();
    let h = harness_with_flags(dir.path(), &[], Arc::default());
    let root = repo(dir.path());
    let mut t = h.create_task(&root, "job-open-pipe", "HEAD").unwrap();
    let result = cell(
        &h,
        &mut t,
        r#"
job = orcharness.run(['sh', '-c', 'sleep 30 & echo started'], timeout=10)
done = job.wait(4)
done['status'], done.get('exitCode'), job.output()
"#,
    );
    assert_eq!(result["value"], "('succeeded', 0, 'started')", "{result}");
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_timeouts_round_positive_fractions_up_to_seconds() {
    let Some(_) = python() else { return };
    let dir = tempdir();
    let h = harness_with_flags(dir.path(), &[], Arc::default());
    let root = repo(dir.path());
    let mut t = h
        .create_task(&root, "job-fractional-timeout", "HEAD")
        .unwrap();
    let result = cell(
        &h,
        &mut t,
        r#"
first = orcharness.run('true', timeout=1.5).wait()
second = orcharness.start_job(['/bin/sh', '-c', 'true'], timeout=2.1).wait()
first['status'], second['status']
"#,
    );
    assert_eq!(result["value"], "('succeeded', 'succeeded')", "{result}");
    let timeouts: Vec<_> = h
        .journal()
        .task_events(&t.id)
        .unwrap()
        .iter()
        .filter(|event| event.kind == "kernel.job_started")
        .map(|event| event.payload["timeout"].as_u64().unwrap())
        .collect();
    assert_eq!(timeouts, [2, 3]);
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_kernels_use_the_task_startup_window_and_name_a_startup_timeout() {
    let Some(python) = python() else { return };
    if orcharness_kernel::sandbox::unwrapped() {
        return;
    }
    let dir = tempdir();
    let root = repo(dir.path());
    let wrapper = dir.path().join("fixture/bin/python");
    std::fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    let quoted = python.to_string_lossy().replace('\'', "'\"'\"'");
    crate::executable_fixture::write(
        &wrapper, format!(
            "#!/bin/sh\ncase \"$TMPDIR\" in\n */jobs/1-1) exec /bin/sleep 30 ;;\n */jobs/1-2) /bin/sleep 5.2 ;;\nesac\nexec '{quoted}' \"$@\"\n"
        ), 0o755,
    );
    let mut config = orcharness_kernel::HarnessConfig::new(dir.path().join("data"));
    config.python = Some(wrapper);
    let approver = Arc::new(orcharness_kernel::permissions::StaticApprover(
        orcharness_kernel::permissions::Decision::Allow,
    ));
    let h =
        orcharness_kernel::Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut t = h.create_task(&root, "job-startup-timeout", "HEAD").unwrap();
    let result = cell(
        &h,
        &mut t,
        r#"
short = orcharness.run('true', timeout=1)
long = orcharness.run('true', timeout=12)
first = short.wait(4)
second = long.wait(10)
first['status'], first.get('error'), second['status']
"#,
    );
    assert_eq!(
        result["value"],
        "('launch_failed', 'The job kernel did not start in time. The command did not run.', 'succeeded')",
        "{result}"
    );
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn harness_with_short_cells(dir: &Path) -> orcharness_kernel::Harness {
    use orcharness_kernel::permissions::{Decision, StaticApprover};
    use orcharness_kernel::{Harness, HarnessConfig};
    let mut config = HarnessConfig::new(dir.join("data"));
    config.exec_timeout = std::time::Duration::from_secs(1);
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_wait_pauses_the_cell_wall_clock_only_while_blocked() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_short_cells(directory.path());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "wait-job", "HEAD").unwrap();
    h.set_mode(&mut t, PermissionMode::Full).unwrap();
    // Gate the command on a file so a slow test runner cannot complete it before the short wait.
    let result = cell(
        &h,
        &mut t,
        r#"
from pathlib import Path
h = orcharness.run('while [ ! -f go ]; do sleep 0.05; done; sleep 2; exit 7', timeout=15)
h.wait(0.15)['status']
"#,
    );
    assert_eq!(result["value"], "'running'", "{result}");
    let result = cell(
        &h,
        &mut t,
        r#"
Path('go').touch()
status = h.wait()
status['status'], status['exitCode']
"#,
    );
    assert_eq!(result["value"], "('failed', 7)", "{result}");
    assert_eq!(cell(&h, &mut t, "status['exitCode']")["value"], "7");
    let result = cell(
        &h,
        &mut t,
        "import time; h.wait(); time.sleep(3); print('too late')",
    );
    assert_eq!(result["status"], "interrupted", "{result}");
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn an_interrupt_or_turn_stop_releases_a_pending_job_wait() {
    use std::time::{Duration, Instant};
    let Some(_) = python() else { return };
    for stop in [false, true] {
        let directory = tempdir();
        let h = harness_with_short_cells(directory.path());
        let root = repo(directory.path());
        let mut t = h.create_task(&root, "interrupt-job", "HEAD").unwrap();
        h.set_mode(&mut t, PermissionMode::Full).unwrap();
        let result = cell(
            &h,
            &mut t,
            "h = orcharness.run('sleep 20', timeout=25); h.id",
        );
        assert_eq!(result["value"], "'1-1'", "{result}");
        let interrupter = t.interrupter();
        let control = t.turn_control();
        let task_id = t.id.clone();
        std::thread::scope(|scope| {
            let signal = scope.spawn(|| {
                let deadline = Instant::now() + Duration::from_secs(5);
                while !h
                    .journal()
                    .task_events(&task_id)
                    .unwrap()
                    .iter()
                    .any(|event| {
                        event.kind == "host.call" && event.payload["method"] == "rlm.job_wait"
                    })
                {
                    assert!(
                        Instant::now() < deadline,
                        "the host never received the wait"
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                if stop {
                    control.stop("test stop");
                } else {
                    assert!(interrupter.interrupt());
                }
                Instant::now()
            });
            let mut engine =
                ScriptedEngine::from_cells(&["h.wait(); raise AssertionError('wait returned')"]);
            let run = h.run_turn(&mut t, "Wait for the command", &mut engine);
            assert!(signal.join().unwrap().elapsed() < Duration::from_secs(2));
            if stop {
                assert!(run.unwrap_err().to_string().contains("test stop"));
            } else {
                assert_eq!(run.unwrap().executed, 1);
            }
        });
        let events = h.journal().task_events(&t.id).unwrap();
        let result = events
            .iter()
            .rfind(|event| event.kind == "kernel.result")
            .unwrap();
        assert_eq!(result.payload["outcome"]["status"], "interrupted");
        if !stop {
            let result = cell(&h, &mut t, "h.status()['status']");
            assert_eq!(result["value"], "'running'", "{result}");
        }
        h.close_task(t).unwrap();
    }
}

/// What the engine received for each `run_code` call.
#[cfg(any(target_os = "macos", target_os = "linux"))]
struct Recording(ScriptedEngine, Arc<Mutex<Vec<String>>>);
#[cfg(any(target_os = "macos", target_os = "linux"))]
impl Engine for Recording {
    fn name(&self) -> &str {
        "scripted"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.0.start_turn(prompt)
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(ToolResult::Completed { output, .. }) = &last {
            self.1.lock().unwrap().push(output["stdout"].to_string());
        }
        self.0.next(last)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn polling_job_status_reuses_host_replies_including_completed_waits() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "poll-job", "HEAD").unwrap();
    h.set_mode(&mut t, PermissionMode::Full).unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            "job = orcharness.run('while [ ! -f go ]; do sleep 0.05; done; exit 7', timeout=30)",
            r#"
from pathlib import Path
import time
same_job = orcharness.job(job.id)
assert same_job.running
time.sleep(0.3)  # Expire the kernel's cache while the job is still running.
before = orcharness._next
for _ in range(12):
    assert same_job.running
    assert orcharness.call('rlm.job_status', id=job.id)['status'] == 'running'
assert 1 <= orcharness._next - before < 8
assert job.wait(0.05)['status'] == 'running'
Path('go').touch()
print(job.wait(10)['exitCode'])
"#,
            r#"
before = orcharness._next
for _ in range(12):
    result = same_job.status()
    assert result['status'] == 'failed'
    result['status'] = 'running'
    assert job.wait(5)['exitCode'] == 7
assert orcharness._next == before
print('terminal status reused')
"#,
        ]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t, "Wait for the job", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results[0].contains("job.wait(timeout=5)"), "{results:?}");
    assert!(results[1].contains('7'), "{results:?}");
    assert!(results[2].contains("terminal status reused"), "{results:?}");
    assert!(results[1..]
        .iter()
        .all(|output| !output.contains("job.wait(timeout=5)")));

    let events = h.journal().task_events(&t.id).unwrap();
    for method in ["rlm.job_status", "rlm.job_wait"] {
        let count = |kind| {
            events
                .iter()
                .filter(|e| e.kind == kind && e.payload["method"] == method)
                .count()
        };
        let calls = count("host.call");
        if method == "rlm.job_wait" {
            assert_eq!(calls, 2);
        } else {
            assert_eq!(calls, 1);
        }
        assert_eq!(count("host.result"), calls);
        let key = format!("host:{method}");
        assert_eq!(
            events
                .iter()
                .filter(|e| e.kind == "permission.decided" && e.payload["key"] == key)
                .count(),
            calls
        );
    }
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn the_wait_reminder_is_english_and_skipped_after_a_cell_that_waited() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "wait-note", "HEAD").unwrap();
    h.set_mode(&mut t, PermissionMode::Full).unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            "print(orcharness.run('true', timeout=30).wait(10)['status'])",
            "orcharness.run('true', timeout=30)",
        ]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t, "Run twice", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert_eq!(results.len(), 2, "{results:?}");
    assert!(results
        .iter()
        .all(|output| !output.contains("job.wait(") && !output.contains("Utilisez")));
    drop(results);
    // A cell that starts a command without waiting hears of `job.wait()`, in English.
    let mut t2 = h.create_task(&root, "wait-note-2", "HEAD").unwrap();
    h.set_mode(&mut t2, PermissionMode::Full).unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            "orcharness.run('true', timeout=30)",
            "orcharness.run('true', timeout=30)",
        ]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t2, "Run once", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert!(
        results[0].contains("Use `job.wait()` to wait for a command to end"),
        "{results:?}"
    );
    assert_eq!(results.len(), 2);
    assert!(!results[1].contains("Use `job.wait()` to wait for a command to end"));
    drop(results);
    h.close_task(t).unwrap();
    h.close_task(t2).unwrap();
}

/// A command the cell waited for is not told again after it; one it did not wait for is.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn only_the_commands_a_cell_did_not_wait_for_are_told_after_it() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "waited", "HEAD").unwrap();
    h.set_mode(&mut t, PermissionMode::Full).unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[r#"
import time
waited = orcharness.run('true', timeout=30)
other = orcharness.run('true', timeout=30)
print(waited.wait(10)['status'])
time.sleep(1)  # `other` ends meanwhile; reading its status would tell its end.
"#]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t, "Run two", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert!(
        results[0].contains("Background commands finished")
            && results[0].contains("1-2: succeeded")
            && !results[0].contains("1-1:"),
        "{results:?}"
    );
    drop(results);
    let events = h.journal().task_events(&t.id).unwrap();
    let noticed: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.jobs_noticed")
        .map(|event| event.payload["ids"].clone())
        .collect();
    assert_eq!(noticed, [json!(["1-2"])]);
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn an_allowed_cell_keeps_one_source_and_cannot_authorize_its_background_command() {
    use orcharness_kernel::permissions::{Decision, Rule, StaticApprover};
    use orcharness_kernel::{Harness, HarnessConfig};

    let Some(_) = python() else { return };
    let dir = tempdir();
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config
        .policy
        .rules
        .insert("host:rlm.job_start".into(), Rule::Deny);
    let h = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let root = repo(dir.path());
    let mut t = h
        .create_task(&root, "job-separate-approval", "HEAD")
        .unwrap();
    let code = "orcharness.run('/bin/true', timeout=20)";
    let mut engine = ScriptedEngine::from_cells(&[code]);
    assert_eq!(
        h.run_turn(&mut t, "Run a command", &mut engine)
            .unwrap()
            .executed,
        1
    );
    let events = h.journal().task_events(&t.id).unwrap();
    let source = events.iter().find(|e| e.kind == "tool.requested").unwrap();
    assert_eq!(source.payload["input"]["code"], code);
    let execution = events.iter().find(|e| e.kind == "kernel.exec").unwrap();
    assert_eq!(execution.payload["toolId"], source.payload["toolId"]);
    assert_eq!(execution.payload["requestSeq"], source.seq);
    assert!(execution.payload.get("code").is_none());
    assert!(events.iter().any(|e| e.kind == "permission.decided"
        && e.payload["key"] == "host:rlm.job_start"
        && e.payload["decision"]["decision"] == "deny"));
    assert!(!events.iter().any(|e| e.kind == "kernel.job_started"));
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn orcharness_kernel_run_takes_a_command_line_and_its_end_comes_with_the_next_result() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "run", "HEAD").unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            "build = orcharness.run('sleep 0.3 && echo built > out.txt && echo done', timeout=30)\nprint(build.id)",
            "print(build.wait(10)['status'])",
            "print(open('out.txt').read())",
        ]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t, "Build", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(!results[0].contains("finished"), "{}", results[0]);
    assert!(results[1].contains("succeeded"), "{}", results[1]);
    // The cell waited for it: its end is not told again.
    assert!(
        !results[1].contains("Background commands finished"),
        "{}",
        results[1]
    );
    assert!(!results[2].contains("Background commands finished"));
    assert!(results[2].contains("built"), "{}", results[2]);
    drop(results);
    let tail = cell(&h, &mut t, "orcharness.job('1-1').output()");
    assert!(tail["value"].as_str().unwrap().contains("done"), "{tail}");
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_command_keeps_plan_mode_read_only_and_bad_commands_are_refused() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "plan-run", "HEAD").unwrap();
    for (code, refusal) in [
        ("orcharness.run('')", "nonempty command"),
        (
            "orcharness.run('true', timeout=0)",
            "timeout from 1 to 86400",
        ),
        (
            "orcharness.run('true', timeout=86401)",
            "timeout from 1 to 86400",
        ),
        ("orcharness.run(42)", "string or a list"),
    ] {
        let refused = cell(&h, &mut t, code);
        assert!(
            refused["error"].as_str().unwrap().contains(refusal),
            "{code}: {refused}"
        );
    }
    h.set_mode(&mut t, PermissionMode::Plan).unwrap();
    let status = cell(
        &h,
        &mut t,
        "orcharness.run('echo no > denied.txt').wait(10)['status']",
    );
    assert_eq!(status["value"], "'failed'", "{status}");
    assert!(!t.worktree.path.join("denied.txt").exists());
    h.close_task(t).unwrap();
}

#[test]
fn jobs_off_leave_no_command_helper() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.jobs=off"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "no-jobs", "HEAD").unwrap();
    let missing = cell(&h, &mut t, "orcharness.run('true')");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("AttributeError"),
        "{missing}"
    );
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_large_combined_output_is_drained_and_reported_as_truncated() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.jobs"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "job-output", "HEAD").unwrap();
    assert_eq!(
        cell(
            &h,
            &mut t,
            r#"
import sys
job = orcharness.start_job([sys.executable, '-I', '-u', '-c', """import sys,time,pathlib
print('a' * 1400000)
print('b' * 1400000, file=sys.stderr)
print('LIVE MARKER')
while not pathlib.Path('release-job').exists():
    time.sleep(0.01)
print('FINAL MARKER')"""], timeout=10)
job.id
"#
        )["value"],
        "'1-1'"
    );
    let result = cell(
        &h,
        &mut t,
        r#"
import time
for _ in range(120):
    live = job.tail()
    if 'LIVE MARKER' in live['text']:
        break
    time.sleep(0.025)
assert live['truncated'] and 'LIVE MARKER' in live['text']
open('release-job', 'w').close()
for _ in range(60):
    status = job.status()['status']
    if status != 'running':
        break
    time.sleep(0.05)
status, job.tail()['truncated'], 'FINAL MARKER' in job.tail()['text']
"#,
    );
    assert_eq!(result["value"], "('succeeded', True, True)", "{result}");
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_timeout_kills_descendants_and_masks_split_output() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.jobs"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "timeout", "HEAD").unwrap();
    let secret = "fixture-alpha-31-value";
    std::fs::write(t.worktree.path.join(".env"), format!("PASSWORD={secret}\n")).unwrap();
    let started = cell(
        &h,
        &mut t,
        r#"
import shlex, sys
child = 'echo ready > "$ORCHARNESS_KERNEL_JOB_SCRATCH/child"; sleep 2; touch "$ORCHARNESS_KERNEL_JOB_SCRATCH/escaped"'
if sys.platform.startswith('linux'):
    descendant = 'setsid /bin/sh -c ' + shlex.quote(child)
else:
    descendant = '/bin/sh -c ' + shlex.quote(child)
work = 'v=$(cut -d= -f2 .env); printf "%.10s" "$v"; sleep 0.1; printf "%s\\n" "${v#??????????}"; '
job = orcharness.start_job(['/bin/sh', '-c', work + descendant + ' & wait'], timeout=1)
job.id
"#,
    );
    assert_eq!(started["value"], "'1-1'");
    let started = std::time::Instant::now();
    let result = cell(
        &h,
        &mut t,
        "import time\ntime.sleep(1.2)\njob.status(), job.tail()",
    );
    let value = result["value"].as_str().unwrap();
    assert!(value.contains("timed_out"), "{result}");
    assert!(value.contains("secret expurgé"), "{result}");
    assert!(!value.contains(secret));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let scratch = directory.path().join("data/scratch/timeout/jobs/1-1");
    assert!(scratch.join("child").is_file());
    std::thread::sleep(std::time::Duration::from_millis(1250));
    assert!(
        !scratch.join("escaped").exists(),
        "a child survived the job"
    );
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_timed_out_job_gets_sigterm_before_its_group_is_killed() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.jobs"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "term", "HEAD").unwrap();
    // A command that cleans up on SIGTERM, as git removes its index.lock.
    let started = cell(
        &h,
        &mut t,
        r#"
work = 'trap "echo cleaned > \"$ORCHARNESS_KERNEL_JOB_SCRATCH/cleaned\"; exit 0" TERM; while :; do sleep 0.1; done'
job = orcharness.start_job(['/bin/sh', '-c', work], timeout=1)
job.id
"#,
    );
    assert_eq!(started["value"], "'1-1'");
    let result = cell(&h, &mut t, "job.wait(10)");
    assert!(
        result["value"].as_str().unwrap().contains("timed_out"),
        "{result}"
    );
    let scratch = directory.path().join("data/scratch/term/jobs/1-1");
    assert!(
        scratch.join("cleaned").is_file(),
        "the command was killed without SIGTERM"
    );
    h.close_task(t).unwrap();
}

// Background commands (`orcharness.run`) have no Windows backend yet (docs/agents/kernel-jobs.md).
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_wakes_are_on_by_default_deduplicated_and_can_be_turned_off() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "wake", "HEAD").unwrap();
    for id in ["1-1", "1-2"] {
        h.journal()
            .append(
                &t.id,
                Some(1),
                "kernel.job_finished",
                json!({"id": id, "status": "succeeded", "durationMs": 42}),
            )
            .unwrap();
    }
    // The task's own commands wake it without an opt-in, once.
    assert!(h.admit_mail_turn(&t.id).unwrap());
    assert!(!h.admit_mail_turn(&t.id).unwrap());
    cell(&h, &mut t, "True");
    let events = h.journal().task_events(&t.id).unwrap();
    assert!(events.iter().any(
        |event| event.kind == "mail.wake" && event.payload["rlmJobs"] == json!(["1-1", "1-2"])
    ));
    // The turn still tells them, and the cell after it does not tell them again.
    assert!(events
        .iter()
        .any(|event| event.kind == "turn.started"
            && event.payload["rlmJobs"] == json!(["1-1", "1-2"])));
    assert!(!events
        .iter()
        .any(|event| event.kind == "kernel.jobs_noticed"));
    // Turned off by the session: no wake, the next human turn still hears of them.
    h.set_wake(&t.id, false).unwrap();
    h.journal()
        .append(
            &t.id,
            Some(2),
            "kernel.job_finished",
            json!({"id": "2-1", "status": "failed", "exitCode": 2, "durationMs": 5}),
        )
        .unwrap();
    assert!(!h.admit_mail_turn(&t.id).unwrap());
    cell(&h, &mut t, "True");
    let events = h.journal().task_events(&t.id).unwrap();
    assert!(events
        .iter()
        .any(|event| event.kind == "turn.started" && event.payload["rlmJobs"] == json!(["2-1"])));
    h.close_task(t).unwrap();
}

#[test]
fn interrupted_job_is_recovered_once() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.jobs"], Arc::default());
    let root = repo(directory.path());
    let t = h.create_task(&root, "recover", "HEAD").unwrap();
    h.close_task(t).unwrap();
    h.journal()
        .append(
            "recover",
            Some(1),
            "kernel.job_started",
            json!({"id": "1-1"}),
        )
        .unwrap();
    let reopened = h.reopen_task("recover").unwrap();
    h.close_task(reopened.task).unwrap();
    let reopened = h.reopen_task("recover").unwrap();
    let events = h.journal().task_events("recover").unwrap();
    let stopped: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.job_finished")
        .collect();
    assert_eq!(stopped.len(), 1);
    assert_eq!(stopped[0].payload["status"], "interrupted");
    h.close_task(reopened.task).unwrap();
}

/// A command's CPU time follows its own timeout, not a cell's: four jobs asked for 400
/// and 900 s all ended `failed` at the 240 s a 60 s cell may use. A cap that does stop a
/// command is named, with its value, in its status and in what the model reads.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_command_gets_cpu_time_for_its_own_timeout_and_a_cap_that_stops_it_is_named() {
    use orcharness_kernel::kernel::Cap;
    use orcharness_kernel::permissions::{Decision, StaticApprover};
    use orcharness_kernel::{Harness, HarnessConfig};
    let Some(_) = python() else { return };
    let directory = tempdir();
    let mut config = HarnessConfig::new(directory.path().join("data"));
    // A cell may use 1 s of CPU in its 10 s: a command gets a tenth of its timeout.
    config.exec_timeout = std::time::Duration::from_secs(10);
    config.cell_cpu = Cap::Set(std::time::Duration::from_secs(1));
    let h = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "job-cpu", "HEAD").unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let burn = "import sys\nburn = lambda s: [sys.executable, '-c', f'import time\\nt = time.process_time()\\nwhile time.process_time() - t < {s}: pass']";
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            burn,
            // 2 s of CPU: over a cell's 1 s, within the 3 s of a 30 s command.
            "s = orcharness.run(burn(2), timeout=30).wait()\nprint(s['status'], s['exitCode'])",
            // 20 s of CPU: over the 1 s of a 10 s command. Not waited for, so the notice
            // after the cell tells its end (a wait returns `limit` itself).
            "import time\norcharness.run(burn(20), timeout=10)\ntime.sleep(4)",
        ]),
        Arc::clone(&results),
    );
    h.run_turn(&mut t, "Burn", &mut engine).unwrap();
    let results = results.lock().unwrap();
    assert_eq!(results.len(), 3, "{results:?}");
    assert!(results[1].contains("succeeded 0"), "{}", results[1]);
    assert!(
        results[2].contains("1-2: cpu_limit (stopped by its CPU time limit: ")
            && results[2].contains("over the 1.0 s it may use"),
        "{}",
        results[2]
    );
    drop(results);
    let events = h.journal().task_events(&t.id).unwrap();
    let finished: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.job_finished")
        .map(|event| &event.payload)
        .collect();
    assert_eq!(finished[1]["status"], "cpu_limit", "{finished:?}");
    assert_eq!(finished[1]["limit"]["kind"], "cpu", "{finished:?}");
    assert_eq!(finished[1]["limit"]["limitMs"], 1000, "{finished:?}");
    h.close_task(t).unwrap();
}

/// A cell stopped by the time limit tells the model the limit, what was lost and kept,
/// and the background command that runs longer work: after a kill without that, an agent
/// worked in tiny cautious steps for the rest of its run.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_cell_past_the_time_limit_names_what_was_lost_and_how_to_run_longer() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_short_cells(directory.path());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "slow-cell", "HEAD").unwrap();
    let kept = cell(
        &h,
        &mut t,
        "open('written.txt', 'w').write('x')\nwhile True:\n    pass",
    );
    assert_eq!(kept["status"], "interrupted", "{kept}");
    let stubborn = "import time\nwhile True:\n    try:\n        time.sleep(5)\n    except KeyboardInterrupt:\n        pass";
    let killed = cell(&h, &mut t, stubborn);
    assert_eq!(killed["status"], "timed_out", "{killed}");
    for (result, said) in [(&kept, "kept its state"), (&killed, "are gone")] {
        let error = result["error"].as_str().unwrap_or_default();
        assert!(
            error.contains(said)
                && error.contains("1 s")
                && error.contains("orcharness.run(command, timeout=600)"),
            "{result}"
        );
    }
    assert!(t.worktree.path.join("written.txt").exists());
    h.close_task(t).unwrap();
}

/// Invoked explicitly with Bun installed. This keeps the Rust-only suite standalone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
#[ignore = "requires Bun to read the sandboxed kernel's fixture journal"]
fn the_job_measurement_matches_a_real_fixture_journal() {
    use orcharness_kernel::permissions::Decision;
    use orcharness_kernel::{Harness, HarnessConfig};

    assert!(
        python().is_some(),
        "the fixture requires real sandboxed Python"
    );
    let directory = tempdir();
    let data = directory.path().join("data");
    let h = Harness::open(
        HarnessConfig::new(data.clone()),
        Arc::new(orcharness_kernel::permissions::StaticApprover(
            Decision::Allow,
        )),
        Arc::new(Collect::default()),
    )
    .unwrap();
    let root = repo(directory.path());
    std::fs::create_dir(root.join(".github")).unwrap();
    std::fs::write(root.join(".github/ci.yml"), "ci").unwrap();
    crate::support::git(&root, &["add", "."]);
    crate::support::git(&root, &["commit", "-q", "-m", "ci"]);
    let mut task = h.create_task(&root, "jobs-report-fixture", "HEAD").unwrap();
    // Let the shell resolve true: macOS has no /bin/true.
    let mut engine = ScriptedEngine::from_cells(&[
        "import time
job = orcharness.run('true', timeout=20)
assert job.wait(5)['status'] == 'succeeded'
orcharness.run('true', timeout=20)
time.sleep(1)",
        "assert 2 + 2 == 4",
    ]);
    // Add an unrelated permission card without changing the jobs' mode.
    let mut card =
        ScriptedEngine::from_cells(&["orcharness.write_file('.github/report-fixture.txt', 'ok')"]);
    h.run_turn(&mut task, "Run two fixture commands", &mut engine)
        .unwrap();
    h.run_turn(&mut task, "Request one protected write", &mut card)
        .unwrap();
    h.close_task(task).unwrap();
    let events = h.journal().task_events("jobs-report-fixture").unwrap();
    let durations: Vec<u64> = events
        .iter()
        .filter(|e| e.kind == "kernel.job_finished")
        .map(|e| {
            assert_eq!(e.payload["status"], "succeeded", "{}", e.payload);
            assert_eq!(e.payload["exitCode"], 0, "{}", e.payload);
            e.payload["durationMs"].as_u64().unwrap()
        })
        .collect();
    assert_eq!(durations.len(), 2);
    drop(h);

    let journal = data.join("journal.sqlite3");
    let before = std::fs::read(&journal).unwrap();
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tools/bench/scripts/jobs-report.ts");
    let output = std::process::Command::new("bun")
        .arg(script)
        .arg(&journal)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let measured = &report[0]["tasks"][0];
    assert_eq!(measured["taskId"], "jobs-report-fixture");
    assert_eq!(measured["cells"], 3);
    assert_eq!(measured["cellsWithStarts"], 1);
    assert_eq!(measured["sameCellWaited"], 1);
    assert_eq!(measured["sameCellWaitConfirmed"], 1);
    assert_eq!(measured["sameCellWaitedShare"], 0.5);
    assert_eq!(measured["jobsStarted"], 2);
    assert_eq!(
        measured["jobDurationMs"]["total"],
        durations.iter().sum::<u64>()
    );
    assert_eq!(measured["sameCellWaitedDurationMs"]["total"], durations[0]);
    assert_eq!(measured["permissionCards"], 1);
    assert_eq!(measured["jobStartCards"], 0);
    assert_eq!(std::fs::read(journal).unwrap(), before);
}
