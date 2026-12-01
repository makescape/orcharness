use crate::support::{cell, harness_with_flags, python, repo, tempdir, Collect};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex};
use termorcharness::engine::{
    Engine, EngineError, EngineStep, ScriptedEngine, TokenUsage, ToolResult,
};
use termorcharness::harness::{AgentDeadline, AgentSource, Budget};
use termorcharness::permissions::PermissionMode;

#[test]
fn awaits_keep_variables_and_cancel_suspended_tasks() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "async", "HEAD").unwrap();
    let result = cell(
        &h,
        &mut t,
        r#"
import asyncio
seen = []
async def pending():
    try:
        await asyncio.sleep(300)
    finally:
        seen.append('cancelled')
async def value():
    await asyncio.sleep(0)
    return 17
background = asyncio.create_task(pending())
await value()
"#,
    );
    assert_eq!(result["value"], "17");
    assert_eq!(
        cell(&h, &mut t, "seen, background.cancelled()")["value"],
        "(['cancelled'], True)"
    );
    h.close_task(t).unwrap();
}

#[test]
fn json_state_reopens_at_a_checkpoint_and_is_invalidated_by_restore() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm_state"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "state", "HEAD").unwrap();
    let data = "termorcharness.state.save('rows', [{'count': 7}])";
    assert_eq!(cell(&h, &mut t, data)["status"], "ok");
    let refused = cell(
        &h,
        &mut t,
        "termorcharness.state.save('large', 'x' * (1024 * 1024))",
    );
    assert!(refused["error"].as_str().unwrap().contains("1 MiB"));
    h.close_task(t).unwrap();
    let mut reopened = h.reopen_task("state").unwrap();
    assert!(reopened
        .recap
        .contains("termorcharness.state.load(name): rows"));
    assert_eq!(
        cell(
            &h,
            &mut reopened.task,
            "termorcharness.state.load('rows')[0]['count']"
        )["value"],
        "7"
    );
    h.restore_checkpoint(&mut reopened.task, "base").unwrap();
    assert_eq!(
        cell(&h, &mut reopened.task, "termorcharness.state.load('rows')")["status"],
        "error"
    );
    h.close_task(reopened.task).unwrap();
}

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
job = termorcharness.start_job(['/bin/sh', '-c', 'sleep 1; echo written > made.txt; echo marker > "$TERMORCHARNESS_JOB_SCRATCH/output"; cat "$TERMORCHARNESS_JOB_SCRATCH/output"'])
job.id
"#,
    );
    assert_eq!(started["value"], "'1-1'");
    let done = cell(&h, &mut t, "job.wait(10)");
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
    // Told once, with the result of the cell during which it ended, never again at a turn.
    let noticed: Vec<_> = events
        .iter()
        .filter(|event| event.kind == "kernel.jobs_noticed")
        .collect();
    assert_eq!(noticed.len(), 1);
    assert_eq!(noticed[0].payload["ids"], json!(["1-1"]));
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
        .starts_with("/bin/sh -c sleep 1;"));
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn harness_with_short_cells(dir: &Path) -> termorcharness::Harness {
    use termorcharness::permissions::{Decision, StaticApprover};
    use termorcharness::{Harness, HarnessConfig};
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
h = termorcharness.run('while [ ! -f go ]; do sleep 0.05; done; sleep 2; exit 7', timeout=15)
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
            "h = termorcharness.run('sleep 20', timeout=25); h.id",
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
            "job = termorcharness.run('while [ ! -f go ]; do sleep 0.05; done; exit 7', timeout=30)",
            r#"
from pathlib import Path
import time
same_job = termorcharness.job(job.id)
assert same_job.running
time.sleep(0.3)  # Expire the kernel's cache while the job is still running.
before = termorcharness._next
for _ in range(12):
    assert same_job.running
    assert termorcharness.call('rlm.job_status', id=job.id)['status'] == 'running'
assert 1 <= termorcharness._next - before < 8
assert job.wait(0.05)['status'] == 'running'
Path('go').touch()
print(job.wait(10)['exitCode'])
"#,
            r#"
before = termorcharness._next
for _ in range(12):
    result = same_job.status()
    assert result['status'] == 'failed'
    result['status'] = 'running'
    assert job.wait(5)['exitCode'] == 7
assert termorcharness._next == before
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
fn termorcharness_run_takes_a_command_line_and_its_end_comes_with_the_next_result() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &[], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "run", "HEAD").unwrap();
    let results = Arc::new(Mutex::new(Vec::new()));
    let mut engine = Recording(
        ScriptedEngine::from_cells(&[
            "build = termorcharness.run('sleep 0.3 && echo built > out.txt && echo done', timeout=30)\nprint(build.id)",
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
    assert!(
        results[1].contains("Background commands finished")
            && results[1].contains("1-1: succeeded (exit 0)"),
        "{}",
        results[1]
    );
    assert!(!results[2].contains("Background commands finished"));
    assert!(results[2].contains("built"), "{}", results[2]);
    drop(results);
    let tail = cell(&h, &mut t, "termorcharness.job('1-1').output()");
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
        ("termorcharness.run('')", "nonempty command"),
        (
            "termorcharness.run('true', timeout=0)",
            "timeout from 1 to 86400",
        ),
        (
            "termorcharness.run('true', timeout=86401)",
            "timeout from 1 to 86400",
        ),
        ("termorcharness.run(42)", "string or a list"),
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
        "termorcharness.run('echo no > denied.txt').wait(10)['status']",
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
    let missing = cell(&h, &mut t, "termorcharness.run('true')");
    assert!(
        missing["error"]
            .as_str()
            .unwrap()
            .contains("AttributeError"),
        "{missing}"
    );
    h.close_task(t).unwrap();
}

struct Child(Arc<Mutex<Vec<String>>>, bool);
impl AgentSource for Child {
    fn home_engine(&self) -> &str {
        "codex"
    }
    fn connect(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Err("RLM must use the bounded connection".into())
    }
    fn supports_rlm(&self, engine: &str) -> bool {
        engine == "codex"
    }
    fn connect_rlm(
        &self,
        _: &str,
        _: &Path,
        _: &str,
        _: Option<&str>,
        deadline: AgentDeadline,
    ) -> Result<Box<dyn Engine>, String> {
        assert!(deadline.remaining()? <= std::time::Duration::from_secs(60));
        self.0.lock().unwrap().push("connected".into());
        if self.1 {
            return Ok(Box::new(ScriptedEngine::new(vec![
                EngineStep::Usage(vec![TokenUsage {
                    input: 25,
                    output: 5,
                    ..Default::default()
                }]),
                EngineStep::Say {
                    text: "measured result".into(),
                },
            ])));
        }
        Ok(Box::new(ScriptedEngine::new(vec![EngineStep::UseTool {
            id: "denied".into(),
            name: "delegate".into(),
            input: json!({}),
        }])))
    }
}

#[test]
fn rlm_requires_budget_uses_bounded_source_and_refuses_unmeasured_followups() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let log = Arc::<Collect>::default();
    let h = harness_with_flags(directory.path(), &["kernel.rlm"], log);
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "child", "HEAD").unwrap();
    h.set_mode(&mut t, PermissionMode::Plan).unwrap();
    h.set_engine_limit("codex", Some(1)).unwrap();
    let calls = Arc::new(Mutex::new(Vec::new()));
    t.set_agents(Arc::new(Child(Arc::clone(&calls), false)));
    assert!(
        cell(&h, &mut t, "termorcharness.llm_query('Analyze')")["error"]
            .as_str()
            .unwrap()
            .contains("token budget")
    );
    h.set_budget(
        &mut t,
        Budget {
            tokens: Some(5000),
            usd: None,
        },
    )
    .unwrap();
    let result = cell(
        &h,
        &mut t,
        "termorcharness.llm_query('Analyze', context={'selected': [1, 2]})",
    );
    assert_eq!(result["status"], "ok", "{result}");
    assert!(
        result["value"]
            .as_str()
            .unwrap()
            .contains("not available to a sub-agent"),
        "{result}"
    );
    assert!(
        cell(&h, &mut t, "termorcharness.llm_query('Again')")["error"]
            .as_str()
            .unwrap()
            .contains("unknown usage")
    );
    assert_eq!(calls.lock().unwrap().len(), 1);
    h.close_task(t).unwrap();
}

struct CodexParent(ScriptedEngine);
impl Engine for CodexParent {
    fn name(&self) -> &str {
        "codex"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.0.start_turn(prompt)
    }
    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.0.next(last)
    }
}

#[test]
fn a_measured_query_can_use_and_return_the_only_engine_place() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "one-place", "HEAD").unwrap();
    h.set_engine_limit("codex", Some(1)).unwrap();
    h.set_budget(
        &mut t,
        Budget {
            tokens: Some(5000),
            usd: None,
        },
    )
    .unwrap();
    t.set_agents(Arc::new(Child(Arc::default(), true)));
    let mut parent = CodexParent(ScriptedEngine::from_cells(&[
        "termorcharness.llm_query('Measure this')",
    ]));
    h.run_turn(&mut t, "Analyze", &mut parent).unwrap();
    let events = h.journal().task_events(&t.id).unwrap();
    assert!(events.iter().any(|event| event.kind == "kernel.result"
        && event.payload["outcome"]["value"]
            .as_str()
            .is_some_and(|value| value.contains("measured result"))));
    assert!(events.iter().any(|event| event.kind == "budget.usage"
        && event.payload["source"] == "agent"
        && event.payload["added"]["tokens"] == 30));
    assert!(h
        .engine_places()
        .iter()
        .all(|place| place.running.is_empty()));
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn a_large_combined_output_is_drained_and_reported_as_truncated() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "job-output", "HEAD").unwrap();
    assert_eq!(
        cell(
            &h,
            &mut t,
            r#"
import sys
job = termorcharness.start_job([sys.executable, '-I', '-c', "import sys; print('a' * 1400000); print('b' * 1400000, file=sys.stderr)"], timeout=3)
job.id
"#
        )["value"],
        "'1-1'"
    );
    let result = cell(
        &h,
        &mut t,
        r#"
import asyncio
for _ in range(60):
    status = job.status()['status']
    if status != 'running':
        break
    await asyncio.sleep(0.05)
status, job.tail()['truncated']
"#,
    );
    assert_eq!(result["value"], "('succeeded', True)", "{result}");
    h.close_task(t).unwrap();
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn job_timeout_kills_descendants_and_masks_split_output() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "timeout", "HEAD").unwrap();
    let secret = "fixture-alpha-31-value";
    std::fs::write(t.worktree.path.join(".env"), format!("PASSWORD={secret}\n")).unwrap();
    let started = cell(
        &h,
        &mut t,
        r#"
import shlex, sys
child = 'echo ready > "$TERMORCHARNESS_JOB_SCRATCH/child"; sleep 2; touch "$TERMORCHARNESS_JOB_SCRATCH/escaped"'
if sys.platform.startswith('linux'):
    descendant = 'setsid /bin/sh -c ' + shlex.quote(child)
else:
    descendant = '/bin/sh -c ' + shlex.quote(child)
work = 'v=$(cut -d= -f2 .env); printf "%.10s" "$v"; sleep 0.1; printf "%s\\n" "${v#??????????}"; '
job = termorcharness.start_job(['/bin/sh', '-c', work + descendant + ' & wait'], timeout=1)
job.id
"#,
    );
    assert_eq!(started["value"], "'1-1'");
    let started = std::time::Instant::now();
    let result = cell(
        &h,
        &mut t,
        "import asyncio\nawait asyncio.sleep(1.2)\njob.status(), job.tail()",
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

// Background commands (`termorcharness.run`) have no Windows backend yet (docs/agents/kernel-rlm.md).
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
fn interrupted_job_is_recovered_once_and_corrupt_saved_data_is_reported() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(
        directory.path(),
        &["kernel.rlm", "kernel.rlm_state"],
        Arc::default(),
    );
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "recover", "HEAD").unwrap();
    cell(&h, &mut t, "termorcharness.state.save('rows', [2, 3])");
    h.close_task(t).unwrap();
    std::fs::write(
        directory.path().join("data/scratch/recover/rlm-state.json"),
        b"{broken",
    )
    .unwrap();
    h.journal()
        .append(
            "recover",
            Some(1),
            "kernel.job_started",
            json!({"id": "1-1"}),
        )
        .unwrap();
    let reopened = h.reopen_task("recover").unwrap();
    assert!(reopened.recap.contains("unreadable or invalid"));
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

const VARIABLES: &[&str] = &["kernel.rlm_variables"];
const CRASH: &str = "import os\nos._exit(1)";
const KEY: &str = "sk-ant-api03-abcdefghijklmnopqrstuvwxyz";

/// Plays `cells` in one turn and returns what the model read of each result.
fn read_turn(
    h: &termorcharness::Harness,
    task: &mut termorcharness::Task,
    cells: &[&str],
) -> Vec<String> {
    let (mut engine, read) = crate::secret_values::Recording::new(cells);
    h.run_turn(task, "Calcule", &mut engine).unwrap();
    let read = read.lock().unwrap().clone();
    read
}

fn harness_with(dir: &Path, flags: &[&str], cell_timeout: u64) -> termorcharness::Harness {
    use termorcharness::permissions::{Decision, StaticApprover};
    let data = dir.join("data");
    let mut config = termorcharness::HarnessConfig::new(&data);
    let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
    config.flags = termorcharness::flags::Flags::load(&data, None, &flags).unwrap();
    config.exec_timeout = std::time::Duration::from_secs(cell_timeout);
    termorcharness::Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

#[test]
fn a_restarted_kernel_gets_the_json_variables_back_and_is_told_how_many() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), VARIABLES, Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "restart", "HEAD").unwrap();
    let define = format!(
        r#"
import json
rows = [{{'city': 'Lyon', 'sales': 3, 'share': 0.25, 'ok': True, 'note': None}}]
total = 8
deleted = 'soon gone'
changed = [1]
obj = object()
pair = (1, 2)
keyed = {{1: 'a'}}
nan = float('nan')
huge = 2 ** 70
large_float = 1e30
deep = [[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[1]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]
_private = 1
def helper():
    return 1
key = {KEY:?}
pem = '-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA1c2Vjb25kIGxpbmUgb2YgYSBrZXk\n-----END RSA PRIVATE KEY-----\n'
class Meta(type):
    def __hash__(cls):
        raise RuntimeError('a hook of the cell ran')
    def __eq__(cls, other):
        raise RuntimeError('a hook of the cell ran')
class Odd(metaclass=Meta):
    pass
odd = [Odd()]
"#
    );
    let check =
        "[name for name in ('rows', 'total', 'deleted', 'changed', 'obj', 'pair', 'keyed', \
                 'nan', 'huge', 'large_float', 'deep', '_private', 'helper', 'key', 'pem', 'odd', \
                 'json') if name in globals()], rows[0]['share'], total";
    let read = read_turn(
        &h,
        &mut t,
        &[
            &define,
            "del deleted\nchanged = object()\n1 / 0",
            CRASH,
            check,
        ],
    );
    assert!(read[0].starts_with("status: ok"), "{}", read[0]);
    assert!(read[1].starts_with("status: error"), "{}", read[1]);
    let last = read.last().unwrap();
    assert!(last.contains("(['rows', 'total'], 0.25, 8)"), "{last}");
    assert!(
        last.contains("NOTE: 2 JSON variable(s) of earlier cells were set again"),
        "{last}"
    );
    assert!(!last.contains("WARNING"), "{last}");
    assert!(
        !read
            .iter()
            .any(|text| text.contains("a hook of the cell ran")),
        "{read:?}"
    );
    let events = h.journal().task_events("restart").unwrap();
    let started = events
        .iter()
        .rev()
        .find(|e| e.kind == "kernel.started")
        .unwrap();
    assert_eq!(started.payload["restored"], 2);
    h.close_task(t).unwrap();

    // Closed, then reopened: nothing comes back, nothing was written.
    let mut reopened = h.reopen_task("restart").unwrap();
    assert!(reopened
        .recap
        .contains("variables, imports and files kept in memory by earlier cells are gone"));
    let after = cell(&h, &mut reopened.task, "'rows' in globals()");
    assert_eq!(after["value"], "False");
    assert!(!directory
        .path()
        .join("data/scratch/restart/rlm-state.json")
        .exists());
    h.close_task(reopened.task).unwrap();
}

#[test]
fn a_missing_snapshot_keeps_the_last_and_an_interrupted_cell_drops_it() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with(directory.path(), VARIABLES, 1);
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "missing", "HEAD").unwrap();
    // The second cell breaks the kernel's walk: no snapshot comes with its result.
    let read = read_turn(
        &h,
        &mut t,
        &[
            "kept = 1",
            "import sys\nsys.modules['__main__']._json_variables = None\nlater = 2",
            CRASH,
            "'kept' in globals(), 'later' in globals()",
        ],
    );
    assert!(read[1].starts_with("status: ok"), "{read:?}");
    assert!(read.last().unwrap().contains("(True, False)"), "{read:?}");
    let read = read_turn(
        &h,
        &mut t,
        &["import time\ntime.sleep(30)", CRASH, "'kept' in globals()"],
    );
    assert!(read[0].starts_with("status: interrupted"), "{}", read[0]);
    let last = read.last().unwrap();
    assert!(last.contains("False"), "{last}");
    assert!(last.contains("WARNING: the kernel restarted"), "{last}");
    h.close_task(t).unwrap();
}

#[test]
fn a_tainted_session_keeps_no_variable() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), VARIABLES, Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "tainted", "HEAD").unwrap();
    let read = read_turn(
        &h,
        &mut t,
        &[
            "early = 1",
            &format!("late = 2\nprint({KEY:?})"),
            CRASH,
            "'early' in globals(), 'late' in globals()",
        ],
    );
    assert!(!t.taint().is_empty());
    let last = read.last().unwrap();
    assert!(last.contains("(False, False)"), "{last}");
    assert!(last.contains("WARNING"), "{last}");
    h.close_task(t).unwrap();
}

#[test]
fn a_restore_drops_the_variables_and_the_flag_off_changes_nothing() {
    let Some(_) = python() else { return };
    let directory = tempdir();
    let h = harness_with_flags(directory.path(), VARIABLES, Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "restored", "HEAD").unwrap();
    cell(&h, &mut t, "kept = [1]");
    h.restore_checkpoint(&mut t, "base").unwrap();
    assert_eq!(cell(&h, &mut t, "'kept' in globals()")["value"], "False");
    h.close_task(t).unwrap();

    let directory = tempdir();
    let h = harness_with_flags(directory.path(), &["kernel.rlm_state"], Arc::default());
    let root = repo(directory.path());
    let mut t = h.create_task(&root, "off", "HEAD").unwrap();
    let read = read_turn(
        &h,
        &mut t,
        &[
            "kept = [1]\ntermorcharness.state.save('rows', [1])",
            CRASH,
            "'kept' in globals()",
        ],
    );
    let last = read.last().unwrap();
    assert!(last.contains("False") && last.contains("WARNING"), "{last}");
    h.close_task(t).unwrap();
    // The explicit state's file is the one it always was.
    let path = directory.path().join("data/scratch/off/rlm-state.json");
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let keys: Vec<_> = saved.as_object().unwrap().keys().cloned().collect();
    assert_eq!(keys, ["checkpoint", "epoch", "task", "values", "version"]);
}
