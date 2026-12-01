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
//! `schedule.skipped`, `schedule.disabled`, `schedules.refused`, `schedules.state_refused`.
//! A task started here has the id `desk-sched-<schedule>-<slot in Unix seconds>`.
mod file;
pub(crate) mod proposals;
mod rule;
mod state;

use crate::workspace;
use crate::HarnessHost;
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{json, Value};
use state::Kept;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use termorcharness_core::flags::Flag;
use termorcharness_rpc::session::TaskState;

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
    /// Enclose the whole tick, including its durable slot mark, in the host's admission gate.
    fn tick(&self, run: &mut dyn FnMut()) {
        run();
    }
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
    let machine = Arc::clone(&ready.reset);
    let spawned = machine.spawn("schedules", move |machine| {
        let runner = HostRunner(place.as_ref());
        if let Ok(ready) = place.host().ready_ref() {
            if let Err(error) = proposals::recover(&ready.harness, &ready.flags, &data_dir) {
                eprintln!("[termorcharness] reprise des propositions : {error}");
            }
        }
        let mut scheduler = Scheduler::open(data_dir, &runner, Utc::now());
        loop {
            if machine.wait(Duration::ZERO) {
                break;
            }
            place.tick(&mut || scheduler.tick(&runner, &chrono::Local, Utc::now()));
            if machine.wait(TICK) {
                break;
            }
        }
    });
    match spawned {
        Ok(_) => true,
        Err(error) => {
            eprintln!("[termorcharness] planifications non démarrées : {error}");
            false
        }
    }
}

impl HarnessHost {
    /// The schedules of this machine and their runs, for a window (`harness_schedules`).
    pub fn schedules(&self) -> Result<termorcharness_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        Ok(file::view(&ready.data_dir))
    }

    /// Replaces the schedules, checked whole first; applied at the loop's next tick.
    pub fn save_schedules(
        &self,
        save: termorcharness_rpc::modules::SchedulesSave,
    ) -> Result<termorcharness_rpc::modules::Schedules, String> {
        let ready = self.ready_ref()?;
        crate::modules::require(&ready.flags, Flag::Schedules, "planifications")?;
        let _edit = proposals::edit();
        let old = file::view(&ready.data_dir);
        for entry in save
            .schedules
            .iter()
            .filter(|entry| entry.approval.is_some())
        {
            let checked = file::checked_entry(entry.clone())?;
            proposals::check_saved(&ready.harness, &checked)?;
        }
        for previous in old
            .schedules
            .into_iter()
            .map(|view| view.entry)
            .filter(|entry| entry.approval.is_some())
        {
            if let Some(next) = save.schedules.iter().find(|entry| entry.id == previous.id) {
                let mut expected = previous;
                expected.enabled = next.enabled;
                if next != &expected {
                    return Err("Une planification approuvée peut être activée, suspendue ou supprimée. Pour en modifier les paramètres, propose une autre planification.".into());
                }
            }
        }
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Progress {
    Starting,
    Ready,
    Finished(String),
    Failed(String),
    Uncertain(String),
}

pub(crate) trait Runner {
    fn check(&self, _schedule: &file::Schedule) -> Result<(), String> {
        Ok(())
    }
    fn start(&self, launch: &Launch) -> Result<(), String>;
    /// The task is starting or in a turn here.
    fn working(&self, task_id: &str) -> bool;
    fn approved_working(&self, task_id: &str) -> bool {
        self.working(task_id)
    }
    /// The journal already has events of the task.
    fn known(&self, task_id: &str) -> Result<bool, String>;
    fn progress(&self, task_id: &str) -> Progress {
        match self.known(task_id) {
            Ok(true) => Progress::Ready,
            Ok(false) => Progress::Uncertain("démarrage interrompu avant sa confirmation".into()),
            Err(error) => Progress::Uncertain(format!("journal illisible : {error}")),
        }
    }
    fn record(&self, kind: &str, payload: Value);
    fn record_once(&self, kind: &str, payload: Value) -> Result<(), String> {
        self.record(kind, payload);
        Ok(())
    }
}

struct HostRunner<'a, P: Place>(&'a P);

impl<P: Place> Runner for HostRunner<'_, P> {
    fn record_once(&self, kind: &str, payload: Value) -> Result<(), String> {
        use sha2::{Digest, Sha256};
        let schedule = payload["schedule"]
            .as_str()
            .ok_or("événement sans planification")?;
        let task = payload["taskId"].as_str().ok_or("événement sans tâche")?;
        let digest = format!(
            "{:x}",
            Sha256::digest(format!("{schedule}\0{task}").as_bytes())
        );
        self.0
            .host()
            .ready_ref()?
            .harness
            .journal()
            .append_schedule_lifecycle(kind, &digest, payload)
            .map(|_| ())
            .map_err(|error| error.to_string())
    }
    fn progress(&self, task_id: &str) -> Progress {
        let view = match self.0.host().sessions() {
            Ok(sessions) => sessions.get(task_id).map(|session| session.view()),
            Err(error) => return Progress::Uncertain(format!("sessions indisponibles : {error}")),
        };
        let events = match self.0.host().ready_ref().and_then(|ready| {
            ready
                .harness
                .journal()
                .task_events(task_id)
                .map_err(|error| error.to_string())
        }) {
            Ok(events) => events,
            Err(error) => return Progress::Uncertain(format!("journal illisible : {error}")),
        };
        if events
            .iter()
            .any(|event| event.kind == "session.engine_ready")
        {
            if let Some(started) = events.iter().find(|event| event.kind == "turn.started") {
                if let Some(done) = events.iter().find(|event| {
                    event.turn == started.turn
                        && matches!(
                            event.kind.as_str(),
                            "turn.finished" | "turn.failed" | "turn.interrupted"
                        )
                }) {
                    return Progress::Finished(done.kind.clone());
                }
            }
            return if view.as_ref().is_some_and(|view| {
                matches!(
                    view.state,
                    TaskState::Starting | TaskState::Running | TaskState::Idle
                )
            }) {
                Progress::Ready
            } else {
                Progress::Uncertain(
                    "moteur démarré, résultat inconnu après interruption ; vérifier la tâche"
                        .into(),
                )
            };
        }
        if let Some(view) = &view {
            if view.state == TaskState::Failed {
                return Progress::Failed("démarrage échoué ; voir l’état de la tâche".into());
            }
            return Progress::Starting;
        }
        if events
            .iter()
            .any(|event| event.kind == "session.start_failed")
        {
            return Progress::Failed("démarrage échoué avant le lancement du moteur".into());
        }
        Progress::Uncertain("démarrage interrompu avant sa confirmation".into())
    }
    fn check(&self, schedule: &file::Schedule) -> Result<(), String> {
        let Some(approval) = &schedule.approval else {
            return Ok(());
        };
        let ready = self.0.host().ready_ref()?;
        proposals::check_saved(&ready.harness, schedule)?;
        proposals::verify(&ready.harness, &ready.flags, &schedule.project, approval)
    }

    fn start(&self, launch: &Launch) -> Result<(), String> {
        let ready = self.0.host().ready_ref()?;
        let schedule = launch.schedule;
        self.check(schedule)?;
        // What a window asks of the folder before it starts: `harness_start` checks it again.
        let folder = crate::api::folder(&schedule.project)?;
        let placement = workspace::placement(&ready.data_dir, &folder)?;
        let mut params = json!({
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
        });
        if let Some(approval) = &schedule.approval {
            if let Some(system) = &approval.system {
                params["system"] = json!(system);
                params["systemDigest"] = json!(approval.system_digest);
            }
            params["workers"] = json!(true);
        }
        self.0.start_task(params).map(drop)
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

    fn approved_working(&self, task_id: &str) -> bool {
        if self.working(task_id) {
            return true;
        }
        let Ok(ready) = self.0.host().ready_ref() else {
            return true;
        };
        let Ok(workers) = ready.harness.workers_of(task_id) else {
            return true;
        };
        workers.iter().any(|worker| self.working(&worker.task))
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
            eprintln!("[termorcharness] {kind} non journalisé : {error}");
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
    state_failure: Option<String>,
}

impl Scheduler {
    pub(crate) fn open(data_dir: PathBuf, runner: &impl Runner, now: DateTime<Utc>) -> Self {
        let (kept, state_failure) = match state::read(&data_dir) {
            Ok(kept) => (kept, None),
            Err(reason) => {
                eprintln!("[termorcharness] {reason}");
                runner.record(
                    "schedules.state_refused",
                    json!({ "file": state::path(&data_dir).display().to_string(), "reason": reason, "at": at(now) }),
                );
                (BTreeMap::new(), Some(reason))
            }
        };
        let mut scheduler = Self {
            data_dir,
            kept,
            refused: None,
            state_failure,
        };
        scheduler.settle_interrupted(runner, now);
        scheduler
    }

    /// Reconcile admitted runs without starting a replacement for an uncertain one.
    fn settle_interrupted(&mut self, runner: &impl Runner, now: DateTime<Utc>) {
        let mut changed = false;
        for (id, kept) in &mut self.kept {
            if let Some(task) = kept.starting.clone() {
                let progress = runner.progress(&task);
                let admitted = matches!(
                    progress,
                    Progress::Ready | Progress::Finished(_) | Progress::Failed(_)
                ) || matches!(runner.known(&task), Ok(true));
                if admitted {
                    if let Err(error) = runner.record_once(
                        "schedule.admitted",
                        json!({"schedule": id, "taskId": task, "at": at(now)}),
                    ) {
                        let reason = format!("admission non journalisée : {error}");
                        if kept.start_reason.as_deref() != Some(reason.as_str()) {
                            kept.start_reason = Some(reason);
                            changed = true;
                        }
                        continue;
                    }
                }
                match progress {
                    Progress::Starting => {}
                    Progress::Ready | Progress::Finished(_) => {
                        if let Err(error) = runner.record_once(
                            "schedule.started",
                            json!({"schedule": id, "taskId": task, "at": at(now)}),
                        ) {
                            kept.start_reason = Some(format!("démarrage non journalisé : {error}"));
                            changed = true;
                            continue;
                        }
                        kept.starting = None;
                        kept.start_reason = None;
                        kept.last_task = Some(task.clone());
                        kept.confirmed_task = Some(task.clone());
                        kept.failures = 0;
                        changed = true;
                    }
                    Progress::Failed(error) => {
                        let failures = kept.failures.saturating_add(1);
                        if let Err(journal_error) = runner.record_once("schedule.start_failed", json!({"schedule": id, "taskId": task, "error": error, "failures": failures, "at": at(now)})) {
                            kept.start_reason = Some(format!("échec de démarrage non journalisé : {journal_error}"));
                            changed = true;
                            continue;
                        }
                        kept.starting = None;
                        kept.start_reason = None;
                        kept.failures = failures;
                        kept.finished_task = Some(task.clone());
                        changed = true;
                        if kept.failures >= MAX_FAILURES {
                            let reason = format!(
                                "{} démarrages échoués de suite, le dernier : {error}",
                                kept.failures
                            );
                            runner.record("schedule.disabled", json!({"schedule": id, "failures": kept.failures, "reason": reason, "at": at(now)}));
                            kept.disabled = Some(reason);
                        }
                    }
                    Progress::Uncertain(reason) => {
                        if kept.start_reason.as_deref() != Some(reason.as_str()) {
                            kept.start_reason = Some(reason.clone());
                            changed = true;
                            runner.record("schedule.start_uncertain", json!({"schedule": id, "taskId": task, "reason": reason, "at": at(now)}));
                        }
                    }
                }
            }
            if kept.starting.is_none() {
                if let Some(task) = kept
                    .confirmed_task
                    .as_ref()
                    .filter(|task| kept.finished_task.as_ref() != Some(*task))
                {
                    match runner.progress(task) {
                        Progress::Finished(result) => {
                            if let Err(error) = runner.record_once("schedule.finished", json!({"schedule": id, "taskId": task, "result": result, "at": at(now)})) {
                                kept.start_reason = Some(format!("fin non journalisée : {error}"));
                                changed = true;
                                continue;
                            }
                            kept.finished_task = Some(task.clone());
                            kept.start_reason = None;
                            changed = true;
                        }
                        Progress::Uncertain(reason)
                            if kept.start_reason.as_deref() != Some(reason.as_str()) =>
                        {
                            runner.record("schedule.start_uncertain", json!({"schedule": id, "taskId": task, "reason": reason, "at": at(now)}));
                            kept.start_reason = Some(reason);
                            changed = true;
                        }
                        Progress::Ready if kept.start_reason.is_some() => {
                            kept.start_reason = None;
                            changed = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        if changed {
            if let Err(error) = state::write(&self.data_dir, &self.kept) {
                eprintln!(
                    "[termorcharness] {} non enregistré : {error}",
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
        if self.state_failure.is_some() {
            match state::read(&self.data_dir) {
                Ok(kept) => {
                    self.kept = kept;
                    self.state_failure = None;
                    runner.record("schedules.state_recovered", json!({"at": at(now)}));
                }
                Err(_) => return,
            }
        }
        self.settle_interrupted(runner, now);
        let schedules = match file::read(&self.data_dir) {
            Ok(schedules) => {
                self.refused = None;
                schedules
            }
            Err(reason) => {
                if self.refused.as_deref() != Some(reason.as_str()) {
                    eprintln!("[termorcharness] {reason}");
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
        // Deleting the rule must not erase an occurrence whose outcome is
        // unknown: the same identifier may be created again after a restart.
        self.kept.retain(|id, kept| {
            ids.contains(id.as_str())
                || kept.starting.is_some()
                || kept.start_reason.is_some()
                || kept
                    .confirmed_task
                    .as_ref()
                    .is_some_and(|task| kept.finished_task.as_ref() != Some(task))
        });
        let mut changed = self.kept.len() != before;
        for schedule in &schedules {
            let kept = self
                .kept
                .entry(schedule.id.clone())
                .or_insert_with(|| Kept::new("", now));
            if kept.digest != schedule.digest {
                // A new or edited entry: no slot before now, failures forgotten.
                // The previous run still owns this schedule until it ends.
                let last_task = kept.last_task.take();
                let starting = kept.starting.take();
                let start_reason = kept.start_reason.take();
                let confirmed_task = kept.confirmed_task.take();
                let finished_task = kept.finished_task.take();
                *kept = Kept::new(&schedule.digest, now);
                kept.last_task = last_task;
                kept.starting = starting;
                kept.start_reason = start_reason;
                kept.confirmed_task = confirmed_task;
                kept.finished_task = finished_task;
                changed = true;
            }
            if !schedule.enabled
                || kept.disabled.is_some()
                || kept.starting.is_some()
                || kept.start_reason.is_some()
            {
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
                    if let Err(reason) = runner.check(schedule) {
                        kept.disabled = Some(reason.clone());
                        runner.record(
                            "schedule.disabled",
                            json!({"schedule": schedule.id, "reason": reason, "at": at(now)}),
                        );
                        changed = true;
                        continue;
                    }
                    // Handled, and the task named, on disk before it starts: a host that
                    // dies in the start never starts that id again ([`Self::open`]).
                    kept.last_slot = Some(slot);
                    kept.starting = Some(task_id(&schedule.id, slot));
                    let marked = state::write(&self.data_dir, &self.kept);
                    let kept = self.kept.get_mut(&schedule.id).expect("kept above");
                    fire(runner, schedule, kept, slot, now, marked);
                    if kept.last_task.as_deref() != kept.starting.as_deref() {
                        kept.starting = None;
                    }
                    changed = true;
                }
            }
        }
        if changed {
            if let Err(error) = state::write(&self.data_dir, &self.kept) {
                // Kept in memory meanwhile; after a restart the journal still knows
                // the tasks already started (`known`).
                eprintln!(
                    "[termorcharness] {} non enregistré : {error}",
                    state::path(&self.data_dir).display()
                );
            }
        }
        self.settle_interrupted(runner, now);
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
    if let Some(previous) = kept.last_task.as_deref().filter(|t| {
        if schedule.approval.is_some() {
            runner.approved_working(t)
        } else {
            runner.working(t)
        }
    }) {
        skipped("previous_running", json!({ "previousTask": previous }));
        return;
    }
    // Started before a restart that came before this state was written.
    let known = runner.known(&task_id);
    let started = match (known, marked) {
        (Ok(true), _) => {
            skipped("already_started", Value::Null);
            kept.last_task = Some(task_id.clone());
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
            if let Err(error) = runner.record_once(
                "schedule.admitted",
                json!({"schedule": schedule.id, "taskId": task_id, "at": at(now)}),
            ) {
                kept.start_reason = Some(format!("admission non journalisée : {error}"));
            }
        }
        Err(error) => {
            kept.failures += 1;
            skipped(
                "start_failed",
                json!({ "error": error, "failures": kept.failures }),
            );
            if let Err(journal_error) = runner.record_once(
                "schedule.start_failed",
                json!({
                    "schedule": schedule.id, "taskId": task_id, "error": error,
                    "failures": kept.failures, "at": at(now)
                }),
            ) {
                kept.last_task = Some(task_id.clone());
                kept.start_reason = Some(format!(
                    "échec de démarrage non journalisé : {journal_error}"
                ));
                return;
            }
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
