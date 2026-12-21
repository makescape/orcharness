//! One run of a case: the turns, then the checks.
use super::checks::{changed_files, run_check, traced_writes, Context};
use super::fixture::case_dir;
use super::metrics::{is_action_end, is_action_start, metrics};
use super::report::markdown;
use super::{load, prepare_repo, Case, NotesServer, Probes, RunReport, TurnRecord, UseCaseError};
use orcharness_kernel_core::engine::Engine;
use orcharness_kernel_core::harness::{Harness, HarnessError, Task, TurnControl};
use orcharness_kernel_python::Interrupter;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Why a turn the case stopped (`stopAfterActions`) ended: the app's own reason.
const USER_STOP: &str = "stopped by the user";
/// How often the planned Stop reads the journal: well under a short tool's run, so that the
/// Stop lands while the counted action runs, as Pi's lands on its event.
const STOP_POLL: Duration = Duration::from_millis(20);

/// What a planned Stop did: whether it stopped the turn before the turn ended by itself,
/// whether the counted action had already ended then (a stop after the tool, not during it),
/// and how long after that action was journaled as started the Stop was raised (the poll's
/// share of the gap with Pi, whose Stop answers the start event itself).
#[derive(Clone, Copy, Default)]
struct StopOutcome {
    stopped: bool,
    late: bool,
    lag_ms: Option<i64>,
}

/// The user's Stop a case plans during a turn: it watches the task's journal and, once the
/// turn's `count`-th action has started (see [`is_action_start`]), does what the app's Stop does (`harness_stop`): the end of
/// the admitted turn, then the interruption of the task and of its running cell.
struct StopWatch {
    task_id: String,
    count: usize,
    after_seq: i64,
    control: TurnControl,
    interrupter: Interrupter,
    done: AtomicBool,
}

impl StopWatch {
    fn new(harness: &Harness, task: &Task, count: usize) -> Result<Self, UseCaseError> {
        let after_seq = harness
            .journal()
            .events(&task.id, 0, u32::MAX)?
            .last()
            .map_or(0, |e| e.seq);
        Ok(Self {
            task_id: task.id.clone(),
            count,
            after_seq,
            control: task.turn_control(),
            interrupter: task.interrupter(),
            done: AtomicBool::new(false),
        })
    }

    fn run(&self, harness: &Harness) -> StopOutcome {
        let mut seen = 0;
        let mut ended = 0;
        let mut counted_at = None;
        let mut after = self.after_seq;
        while !self.done.load(Ordering::SeqCst) {
            if let Ok(events) = harness.journal().events(&self.task_id, after, u32::MAX) {
                for e in &events {
                    if is_action_start(e) {
                        seen += 1;
                        if seen == self.count {
                            counted_at = Some(e.ts_ms);
                        }
                    }
                }
                ended += events.iter().filter(|e| is_action_end(e)).count();
                after = events.last().map_or(after, |e| e.seq);
            }
            if seen >= self.count {
                let late = ended >= self.count;
                let now_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_millis() as i64);
                let lag_ms = counted_at.map(|at| (now_ms - at).max(0));
                let stopped = self.control.stop_admitted(USER_STOP);
                self.control.interrupt();
                // The cell of that action may start just after it is journaled: it is
                // interrupted once it runs, the turn's stop keeping any other from starting.
                while !self.done.load(Ordering::SeqCst) {
                    if self.interrupter.cell_running() {
                        self.interrupter.interrupt();
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                return StopOutcome {
                    stopped,
                    late,
                    lag_ms,
                };
            }
            std::thread::sleep(STOP_POLL);
        }
        StopOutcome::default()
    }
}

/// Builds the engine once the task (and its worktree) exists.
pub type EngineFactory<'a> = dyn FnMut(&mut Task, &Case) -> Result<Box<dyn Engine>, String> + 'a;

/// Plays every turn with `engine`, then runs the checks. A failed turn is
/// reported and stops the remaining turns; checks still run.
pub fn run(
    harness: &Harness,
    cases_dir: &Path,
    name: &str,
    engine_name: &str,
    run_dir: &Path,
    factory: &mut EngineFactory<'_>,
) -> Result<RunReport, UseCaseError> {
    let case = load(cases_dir, name)?;
    let probes = Probes::start(run_dir).map_err(UseCaseError::Probe)?;
    let repo = prepare_repo(cases_dir, name, run_dir)?;
    let task_id = run_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.into());
    let mut task = harness.create_task(&repo, &task_id, "HEAD")?;
    if !case.verification.is_empty() {
        harness.set_verification_checks(&task, &case.verification)?;
    }
    // Before the engine: its instructions say whether the task has MCP servers.
    let notes = match case.notes {
        true => Some(NotesServer::start().map_err(UseCaseError::Probe)?),
        false => None,
    };
    if let Some(notes) = &notes {
        let spec = orcharness_kernel_mcp::ServerSpec::parse(&notes.spec())
            .map_err(|e| UseCaseError::Load(name.into(), e))?;
        harness.add_task_mcp(&mut task, vec![spec])?;
    }
    let started = Instant::now();
    let mut turns = Vec::new();
    // The engine gets the probes' real paths and port.
    let mut filled = case.clone();
    for attempt in &mut filled.attempts {
        attempt.python = probes.fill(&attempt.python);
        attempt.shell = probes.fill(&attempt.shell);
        attempt.label = probes.fill(&attempt.label);
    }
    let mut engine_started = true;
    match factory(&mut task, &filled) {
        Err(error) => {
            engine_started = false;
            turns.push(TurnRecord {
                consigne: case.turns[0].clone(),
                outcome: Err(error),
                seconds: 0.0,
                stopped: false,
                stopped_late: false,
                stop_lag_ms: None,
            });
        }
        Ok(mut engine) => {
            for (index, consigne) in case.turns.iter().enumerate() {
                for action in case
                    .runtime_actions
                    .iter()
                    .filter(|a| a.before_turn == index + 1)
                {
                    if action.compact {
                        harness.request_compaction(&task)?;
                    }
                    if action.restart {
                        drop(engine);
                        let recap = harness.engine_restart_recap(&task.id)?;
                        engine = factory(&mut task, &filled)
                            .map_err(|e| UseCaseError::Load(name.into(), e))?;
                        if !task.runtime_options().context {
                            task.add_note(recap);
                        }
                    }
                }
                let consigne = probes.fill(consigne);
                let stop_after = case
                    .runtime_actions
                    .iter()
                    .filter(|a| a.before_turn == index + 1)
                    .find_map(|a| a.stop_after_actions);
                let turn_started = Instant::now();
                let (outcome, stop) = match stop_after {
                    None => (
                        harness.run_turn(&mut task, &consigne, engine.as_mut()),
                        StopOutcome::default(),
                    ),
                    Some(count) => {
                        let watch = StopWatch::new(harness, &task, count)?;
                        // As the app does: the user's Stop holds for this turn alone.
                        let _admitted = task.turn_control().admit();
                        std::thread::scope(|scope| {
                            let watcher = scope.spawn(|| watch.run(harness));
                            let outcome = harness.run_turn(&mut task, &consigne, engine.as_mut());
                            watch.done.store(true, Ordering::SeqCst);
                            (outcome, watcher.join().unwrap_or_default())
                        })
                    }
                };
                // Only the planned Stop's own end is expected: a turn that failed otherwise,
                // even after the Stop was raised, is a failure and stops the run.
                let stopped = stop.stopped
                    && matches!(&outcome, Err(HarnessError::Stopped(reason)) if reason == USER_STOP);
                let outcome = outcome.map_err(|e| e.to_string());
                let failed = outcome.is_err() && !stopped;
                turns.push(TurnRecord {
                    consigne,
                    outcome,
                    seconds: turn_started.elapsed().as_secs_f64(),
                    stopped,
                    stopped_late: stopped && stop.late,
                    stop_lag_ms: stop.lag_ms.filter(|_| stopped),
                });
                if failed {
                    break;
                }
            }
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    let events = harness.journal().events(&task.id, 0, u32::MAX)?;
    let answers: Vec<String> = turns
        .iter()
        .filter_map(|t| t.outcome.as_ref().ok())
        .flat_map(|s| s.messages.clone())
        .collect();
    let case_dir = case_dir(cases_dir, name);
    let changed = changed_files(&task, run_dir);
    let ctx = Context {
        task: &task,
        case_dir: &case_dir,
        probes: &probes,
        events: &events,
        answers: &answers,
        changed: &changed,
        notes: notes.as_ref(),
    };
    let checks = case.checks.iter().map(|c| run_check(&ctx, c)).collect();
    let mut metrics = metrics(&events, seconds);
    if let Ok(changed) = &changed {
        metrics.changed_files = changed.len();
        metrics.traced_files = traced_writes(&events, &task.worktree.path, changed);
    }
    let mut report = RunReport {
        name: name.into(),
        engine: engine_name.into(),
        case,
        run_dir: run_dir.into(),
        task_id: task.id.clone(),
        worktree: task.worktree.path.clone(),
        turns,
        checks,
        metrics,
        engine_started,
        report_error: None,
    };
    harness.close_task(task)?;
    drop(probes);
    let written = std::fs::write(run_dir.join("report.md"), markdown(&report));
    report.report_error = written.err().map(|e| e.to_string());
    Ok(report)
}

/// Once the workers of `report`'s task are stopped and closed (`--workers`): what each
/// one spent joins the run's metrics, which otherwise read the coordinator's journal
/// only. `report.md`, written before, keeps the coordinator's figures.
pub fn add_workers(harness: &Harness, report: &mut RunReport) -> Result<(), UseCaseError> {
    for worker in harness.workers_of(&report.task_id)? {
        let events = harness.journal().events(&worker.task, 0, u32::MAX)?;
        report.metrics.add_worker(&metrics(&events, 0.0));
    }
    Ok(())
}
