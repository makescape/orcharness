//! Schedules (flag `schedules`, off by default): at the times `schedules.json` of the
//! data directory sets, the host starts an ordinary task through `harness_start`, the
//! call a window makes. The core knows nothing of schedules: engine places, the queue,
//! budgets, project trust and session placement apply as to any task.
//!
//! - [`rule`]: when a schedule is due, pure over a clock and a time zone
//! - [`file`]: `schedules.json`, read again at every tick
//! - [`state`]: the last slot of each schedule, so a restart neither replays nor loses one
//!
//! Time rules only: nothing listens, no port opens. A schedule never asks for more than
//! Auto. A missed slot fires once on return, never a burst; a slot whose previous run
//! still works is skipped; three failed starts in a row stop the schedule until its entry
//! changes. Each decision is journaled on the machine (task id `""`): `schedule.fired`,
//! `schedule.skipped`, `schedule.disabled`, `schedules.refused`, `schedules.state_reset`.
//! A task started here has the id `desk-sched-<schedule>-<slot in Unix seconds>`.
mod file;
mod rule;
mod state;

use crate::workspace;
use crate::HarnessHost;
use chrono::{DateTime, SecondsFormat, Utc};
use escape_core::flags::Flag;
use escape_rpc::session::TaskState;
use serde_json::{json, Value};
use state::Kept;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

pub use file::SCHEDULES_FILE;
pub use state::STATE_FILE;

/// How often the file is read again and the slots checked: a run starts at most this
/// late, and a machine that wakes up fires its missed slot within this.
const TICK: Duration = Duration::from_secs(30);
/// Failed starts in a row after which a schedule stops until its entry changes.
pub const MAX_FAILURES: u32 = 3;

/// Where a host lives: the window's own, or a daemon's, whose starts pass its gate.
pub trait Place: Send + Sync + 'static {
    fn host(&self) -> &HarnessHost;
    /// `harness_start` with these parameters, as a call of the window reaches it here.
    fn start_task(&self, params: Value) -> Result<Value, String>;
}

impl Place for HarnessHost {
    fn host(&self) -> &HarnessHost {
        self
    }

    fn start_task(&self, params: Value) -> Result<Value, String> {
        crate::rpc::dispatch(self, "harness_start", params)
    }
}

/// Starts the scheduler of `place` on a thread of its own, when the flag is on. Off, or
/// a host that did not open: no thread, no file read. Returns whether it started.
pub fn spawn<P: Place>(place: Arc<P>) -> bool {
    let Ok(ready) = place.host().ready_ref() else {
        return false;
    };
    if !ready.flags.on(Flag::Schedules) {
        return false;
    }
    let data_dir = ready.data_dir.clone();
    let spawned = std::thread::Builder::new()
        .name("schedules".into())
        .spawn(move || {
            let runner = HostRunner(place.as_ref());
            let mut scheduler = Scheduler::open(data_dir, &runner, Utc::now());
            loop {
                scheduler.tick(&runner, &chrono::Local, Utc::now());
                std::thread::sleep(TICK);
            }
        });
    match spawned {
        Ok(_) => true,
        Err(error) => {
            eprintln!("[escape] planifications non démarrées : {error}");
            false
        }
    }
}

impl HarnessHost {
    /// The schedules of this machine and their runs, for a window (`harness_schedules`).
    pub fn schedules(&self) -> Result<escape_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        Ok(file::view(&ready.data_dir))
    }

    /// Replaces the schedules, checked whole first; applied at the loop's next tick.
    pub fn save_schedules(
        &self,
        save: escape_rpc::modules::SchedulesSave,
    ) -> Result<escape_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        file::save(&ready.data_dir, &save.schedules)?;
        Ok(file::view(&ready.data_dir))
    }
}

/// A run to start, as the schedule asks it.
pub(crate) struct Launch<'a> {
    pub(crate) task_id: &'a str,
    pub(crate) schedule: &'a file::Schedule,
}

/// What the scheduler needs of a host; tests give it one of their own.
pub(crate) trait Runner {
    fn start(&self, launch: &Launch) -> Result<(), String>;
    /// The task is starting or in a turn here.
    fn working(&self, task_id: &str) -> bool;
    /// The journal already has events of the task.
    fn known(&self, task_id: &str) -> Result<bool, String>;
    fn record(&self, kind: &str, payload: Value);
}

struct HostRunner<'a, P: Place>(&'a P);

impl<P: Place> Runner for HostRunner<'_, P> {
    fn start(&self, launch: &Launch) -> Result<(), String> {
        let ready = self.0.host().ready_ref()?;
        let schedule = launch.schedule;
        // What a window asks of the folder before it starts: `harness_start` checks it again.
        let folder = crate::api::folder(&schedule.project)?;
        let placement = workspace::placement(&ready.data_dir, &folder)?;
        self.0
            .start_task(json!({
                "taskId": launch.task_id,
                "repo": folder.display().to_string(),
                "engine": schedule.engine.id(),
                "instance": schedule.instance,
                "placement": placement,
                "permissionMode": schedule.mode,
                "consigne": schedule.prompt,
                "attachments": [],
                "model": schedule.model,
                "effort": schedule.effort,
            }))
            .map(drop)
    }

    fn working(&self, task_id: &str) -> bool {
        self.0.host().sessions().is_ok_and(|sessions| {
            sessions.get(task_id).is_some_and(|session| {
                matches!(
                    session.view().state,
                    TaskState::Starting | TaskState::Running
                )
            })
        })
    }

    fn known(&self, task_id: &str) -> Result<bool, String> {
        let ready = self.0.host().ready_ref()?;
        let events = ready
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        Ok(!events.is_empty())
    }

    fn record(&self, kind: &str, payload: Value) {
        let Ok(ready) = self.0.host().ready_ref() else {
            return;
        };
        if let Err(error) = ready.harness.journal().append("", None, kind, payload) {
            eprintln!("[escape] {kind} non journalisé : {error}");
        }
    }
}

/// The task a slot of a schedule starts: the same for the same slot, so a restart finds
/// in the journal a run it already started.
pub(crate) fn task_id(schedule: &str, slot: DateTime<Utc>) -> String {
    format!("desk-sched-{schedule}-{}", slot.timestamp())
}

fn at(time: DateTime<Utc>) -> String {
    time.to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub(crate) struct Scheduler {
    data_dir: PathBuf,
    kept: BTreeMap<String, Kept>,
    /// The reason the file was last refused, journaled once until it changes.
    refused: Option<String>,
}

impl Scheduler {
    pub(crate) fn open(data_dir: PathBuf, runner: &impl Runner, now: DateTime<Utc>) -> Self {
        let kept = match state::read(&data_dir) {
            Ok(kept) => kept,
            Err(reason) => {
                eprintln!("[escape] {reason}");
                runner.record(
                    "schedules.state_reset",
                    json!({ "file": state::path(&data_dir).display().to_string(), "reason": reason, "at": at(now) }),
                );
                BTreeMap::new()
            }
        };
        let mut scheduler = Self {
            data_dir,
            kept,
            refused: None,
        };
        scheduler.settle_interrupted(runner, now);
        scheduler
    }

    /// Starts the last run of the host left half done: the journal knows the task (it
    /// started), or it does not and never will (the host died before `task.created`).
    /// Either way the slot was handled: never started a second time under its id.
    fn settle_interrupted(&mut self, runner: &impl Runner, now: DateTime<Utc>) {
        let mut changed = false;
        for (id, kept) in &mut self.kept {
            let Some(task) = kept.starting.take() else {
                continue;
            };
            changed = true;
            match runner.known(&task) {
                Ok(true) => {
                    kept.last_task = Some(task);
                    kept.failures = 0;
                }
                known => {
                    let mut payload = json!({
                        "schedule": id,
                        "slot": kept.last_slot.map(at),
                        "taskId": task,
                        "reason": "start_interrupted",
                        "at": at(now),
                    });
                    if let Err(error) = known {
                        payload["error"] = json!(format!("journal illisible : {error}"));
                    }
                    runner.record("schedule.skipped", payload);
                }
            }
        }
        if changed {
            if let Err(error) = state::write(&self.data_dir, &self.kept) {
                eprintln!(
                    "[escape] {} non enregistré : {error}",
                    state::path(&self.data_dir).display()
                );
            }
        }
    }

    pub(crate) fn tick(
        &mut self,
        runner: &impl Runner,
        zone: &impl rule::Zone,
        now: DateTime<Utc>,
    ) {
        let schedules = match file::read(&self.data_dir) {
            Ok(schedules) => {
                self.refused = None;
                schedules
            }
            Err(reason) => {
                if self.refused.as_deref() != Some(reason.as_str()) {
                    eprintln!("[escape] {reason}");
                    runner.record(
                        "schedules.refused",
                        json!({
                            "file": self.data_dir.join(SCHEDULES_FILE).display().to_string(),
                            "reason": reason,
                        }),
                    );
                    self.refused = Some(reason);
                }
                return;
            }
        };
        let ids: BTreeSet<&str> = schedules.iter().map(|s| s.id.as_str()).collect();
        let before = self.kept.len();
        self.kept.retain(|id, _| ids.contains(id.as_str()));
        let mut changed = self.kept.len() != before;
        for schedule in &schedules {
            let kept = self
                .kept
                .entry(schedule.id.clone())
                .or_insert_with(|| Kept::new("", now));
            if kept.digest != schedule.digest {
                // A new or edited entry: no slot before now, failures forgotten.
                *kept = Kept::new(&schedule.digest, now);
                changed = true;
            }
            if !schedule.enabled || kept.disabled.is_some() {
                continue;
            }
            match rule::decide(&schedule.rule, zone, kept.anchor(), now) {
                rule::Decision::Wait => {}
                rule::Decision::ResetClock => {
                    runner.record(
                        "schedule.skipped",
                        json!({
                            "schedule": schedule.id,
                            "reason": "clock_reset",
                            "anchor": at(kept.anchor()),
                            "at": at(now),
                        }),
                    );
                    kept.since = now;
                    kept.last_slot = None;
                    changed = true;
                }
                rule::Decision::Fire(slot) => {
                    // Handled, and the task named, on disk before it starts: a host that
                    // dies in the start never starts that id again ([`Self::open`]).
                    kept.last_slot = Some(slot);
                    kept.starting = Some(task_id(&schedule.id, slot));
                    let marked = state::write(&self.data_dir, &self.kept);
                    let kept = self.kept.get_mut(&schedule.id).expect("kept above");
                    fire(runner, schedule, kept, slot, now, marked);
                    kept.starting = None;
                    changed = true;
                }
            }
        }
        if changed {
            if let Err(error) = state::write(&self.data_dir, &self.kept) {
                // Kept in memory meanwhile; after a restart the journal still knows
                // the tasks already started (`known`).
                eprintln!(
                    "[escape] {} non enregistré : {error}",
                    state::path(&self.data_dir).display()
                );
            }
        }
    }
}

/// `slot` is due: handled once here, whatever happens to its start.
fn fire(
    runner: &impl Runner,
    schedule: &file::Schedule,
    kept: &mut Kept,
    slot: DateTime<Utc>,
    now: DateTime<Utc>,
    marked: std::io::Result<()>,
) {
    kept.last_slot = Some(slot);
    let task_id = task_id(&schedule.id, slot);
    let skipped = |reason: &str, extra: Value| {
        let mut payload = json!({
            "schedule": schedule.id,
            "slot": at(slot),
            "taskId": task_id,
            "reason": reason,
            "at": at(now),
        });
        if let (Some(payload), Some(extra)) = (payload.as_object_mut(), extra.as_object()) {
            payload.extend(extra.clone());
        }
        runner.record("schedule.skipped", payload);
    };
    if let Some(previous) = kept.last_task.as_deref().filter(|t| runner.working(t)) {
        skipped("previous_running", json!({ "previousTask": previous }));
        return;
    }
    // Started before a restart that came before this state was written.
    let known = runner.known(&task_id);
    let started = match (known, marked) {
        (Ok(true), _) => {
            skipped("already_started", Value::Null);
            kept.last_task = Some(task_id.clone());
            kept.failures = 0;
            return;
        }
        // Without its mark on disk, a start could happen twice after a restart.
        (Ok(false), Err(error)) => Err(format!(
            "{} non enregistré avant le démarrage : {error}",
            state::STATE_FILE
        )),
        (Ok(false), Ok(())) => runner.start(&Launch {
            task_id: &task_id,
            schedule,
        }),
        (Err(error), _) => Err(format!("journal illisible : {error}")),
    };
    match started {
        Ok(()) => {
            kept.failures = 0;
            kept.last_task = Some(task_id.clone());
            runner.record(
                "schedule.fired",
                json!({
                    "schedule": schedule.id,
                    "slot": at(slot),
                    "taskId": task_id,
                    "at": at(now),
                    "lateSeconds": (now - slot).num_seconds(),
                    "engine": schedule.engine.id(),
                    "instance": schedule.instance,
                    "mode": schedule.mode,
                    "project": schedule.project,
                }),
            );
        }
        Err(error) => {
            kept.failures += 1;
            skipped(
                "start_failed",
                json!({ "error": error, "failures": kept.failures }),
            );
            if kept.failures >= MAX_FAILURES {
                let reason = format!(
                    "{} démarrages échoués de suite, le dernier : {error}",
                    kept.failures
                );
                runner.record(
                    "schedule.disabled",
                    json!({
                        "schedule": schedule.id,
                        "failures": kept.failures,
                        "reason": reason,
                        "at": at(now),
                    }),
                );
                kept.disabled = Some(reason);
            }
        }
    }
}

#[cfg(test)]
mod tests;
