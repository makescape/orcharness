//! One run of a case: the turns, then the checks.
use super::checks::{changed_files, run_check, traced_writes, Context};
use super::fixture::case_dir;
use super::metrics::metrics;
use super::report::markdown;
use super::{load, prepare_repo, Case, NotesServer, Probes, RunReport, TurnRecord, UseCaseError};
use std::path::Path;
use std::time::Instant;
use termorcharness_core::engine::Engine;
use termorcharness_core::harness::{Harness, Task};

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
        let spec = termorcharness_mcp::ServerSpec::parse(&notes.spec())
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
                let turn_started = Instant::now();
                let outcome = harness
                    .run_turn(&mut task, &consigne, engine.as_mut())
                    .map_err(|e| e.to_string());
                let failed = outcome.is_err();
                turns.push(TurnRecord {
                    consigne,
                    outcome,
                    seconds: turn_started.elapsed().as_secs_f64(),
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
