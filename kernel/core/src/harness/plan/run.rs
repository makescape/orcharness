//! `plan_tasks`, and the plan carried on: the transitions of its started nodes
//! journaled as they are seen, and the nodes whose dependencies are done started
//! as workers, within the limits of workers.
use super::graph::{self, PlanNode};
use super::replay::{replay, replayed, worker_node_state, NodeState, PlanView, ReplayedPlan};
use crate::engine_tools::{MAX_RUNNING_WORKERS, MAX_WORKERS};
use crate::harness::workers::{launch, PlanSlot, Refusal, Spawn, WorkerState};
use crate::harness::{Harness, HarnessError, Task};
use crate::taint::TaintSource;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

// All triggers for one coordinator must replay and admit against the same state.
static PLAN_LOCKS: OnceLock<Mutex<HashMap<String, Weak<Mutex<()>>>>> = OnceLock::new();

pub(in crate::harness) fn coordinator_lock(id: &str) -> Arc<Mutex<()>> {
    let mut locks = PLAN_LOCKS
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(id).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(Mutex::new(()));
    locks.insert(id.to_owned(), Arc::downgrade(&lock));
    lock
}

/// Serialize different hosts using the same data directory across replay and admission.
pub(in crate::harness) fn coordinator_file_lock(
    data: &std::path::Path,
    id: &str,
) -> Result<std::fs::File, String> {
    plan_file_lock(data, id, std::time::Duration::from_secs(5))
}

pub(in crate::harness) fn coordinator_turn_file_lock(
    data: &std::path::Path,
    id: &str,
) -> Result<std::fs::File, String> {
    plan_file_lock(
        data,
        &format!("mission-turn:{id}"),
        std::time::Duration::ZERO,
    )
}

fn plan_file_lock(
    data: &std::path::Path,
    id: &str,
    wait: std::time::Duration,
) -> Result<std::fs::File, String> {
    let directory = data.join("plan-locks");
    if std::fs::symlink_metadata(&directory).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("plan lock folder replaced by a link".into());
    }
    orcharness_kernel_platform::private_dir(&directory).map_err(|error| error.to_string())?;
    let path = directory.join(format!("{:x}.lock", Sha256::digest(id.as_bytes())));
    if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("plan lock replaced by a link".into());
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x0020_0000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = orcharness_kernel_platform::private_file(&mut options)
        .open(path)
        .map_err(|error| error.to_string())?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if file
            .metadata()
            .map_err(|error| error.to_string())?
            .file_attributes()
            & 0x400
            != 0
        {
            return Err("plan lock replaced by a link".into());
        }
    }
    // Another host, or a child between fork and exec, can briefly retain the
    // lock even after this process released its local mutex. Retry only a
    // bounded interval; a stuck host remains an explicit, recoverable hold.
    let deadline = std::time::Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => {
                return Err(format!(
                    "plan admission already running or lock unavailable: {error}"
                ))
            }
        }
    }
    Ok(file)
}

/// Why a plan of a removed feature (automatic, combining or revised) stays where it is.
pub const RETIRED_PLAN: &str =
    "this plan uses a retired orchestration function: it no longer advances, declare a new plan for the remaining steps";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declare {
    tasks: Vec<PlanNode>,
}

/// Only plans of a removed feature are left open: resuming would move none of them.
fn only_retired_open(plans: &[ReplayedPlan]) -> bool {
    let open = |retired: bool| {
        plans
            .iter()
            .any(|plan| plan.retired == retired && !plan.view.finished())
    };
    open(true) && !open(false)
}

impl Harness {
    /// Reports whether the coordinator's journal currently pauses new plan launches.
    pub fn plan_is_paused(&self, task_id: &str) -> Result<bool, HarnessError> {
        Ok(plan_paused(&self.events_of(task_id)?))
    }

    /// What `wait` tells the model of paused plan admissions: to resume the plan, unless
    /// only retired plans are open, whose resume [`Self::set_plan_paused`] refuses. With
    /// both kinds open, it names the plans a resume advances and those it never will.
    pub(in crate::harness) fn paused_plan_note(
        &self,
        task_id: &str,
    ) -> Result<Option<String>, HarnessError> {
        let events = self.events_of(task_id)?;
        if !plan_paused(&events) {
            return Ok(None);
        }
        let plans = replayed(&events);
        let open = |retired: bool| -> Vec<&str> {
            plans
                .iter()
                .filter(|plan| plan.retired == retired && !plan.view.finished())
                .map(|plan| plan.view.id.as_str())
                .collect()
        };
        let named = |ids: &[&str]| match ids {
            [id] => format!("plan {id}"),
            ids => format!("plans {}", ids.join(", ")),
        };
        let (ordinary, retired) = (open(false), open(true));
        Ok(Some(match (ordinary.is_empty(), retired.is_empty()) {
            (true, false) => "Plan admissions are paused by the user, and the plans still open \
                 use a removed orchestration feature: they never advance again and cannot be \
                 resumed. Declare a new plan for their remaining steps."
                .into(),
            (false, false) => format!(
                "Plan admissions are paused by the user. Resuming advances {} only; {} uses a \
                 removed orchestration feature, never advances again and cannot be resumed.",
                named(&ordinary),
                named(&retired)
            ),
            _ => "Plan admissions are paused by the user; resume the plan to continue.".into(),
        }))
    }

    /// Pause or resume admissions for a coordinator. The event is written while
    /// holding the same lock as declaration and worker admission.
    pub fn set_plan_paused(&self, task_id: &str, paused: bool) -> Result<(), HarnessError> {
        let lock = coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file_lock =
            coordinator_file_lock(&self.config.data_dir, task_id).map_err(HarnessError::Plan)?;
        let events = self.events_of(task_id)?;
        let plans = replayed(&events);
        if plans.is_empty() {
            return Err(HarnessError::Plan("no plan for this task".into()));
        }
        // Resuming would announce a plan that moves on while only retired ones are left.
        if !paused && only_retired_open(&plans) {
            return Err(HarnessError::Plan(RETIRED_PLAN.into()));
        }
        if plan_paused(&events) != paused {
            self.record(
                task_id,
                None,
                if paused {
                    "plan.paused"
                } else {
                    "plan.resumed"
                },
                json!({}),
            )?;
        }
        Ok(())
    }

    /// `plan_tasks`: checks the plan whole, journals it (`plan.declared`), then starts
    /// the tasks that wait for nothing. A refusal is journaled (`plan.refused`).
    pub(in crate::harness) fn declare_plan(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        if self.missions_enabled() {
            return self.propose_mission(task, turn, tool_id, input);
        }
        let id = {
            let lock = coordinator_lock(&task.id);
            let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let _file_lock =
                coordinator_file_lock(&self.config.data_dir, &task.id).map_err(Refusal::Model)?;
            let nodes = match self.checked_plan(task, input) {
                Ok(nodes) => nodes,
                Err(Refusal::Model(reason)) => {
                    self.record(
                        &task.id,
                        Some(turn),
                        "plan.refused",
                        json!({ "toolId": tool_id, "reason": reason }),
                    )?;
                    return Err(Refusal::Model(reason));
                }
                Err(error) => return Err(error),
            };
            let plans = replay(&self.events_of(&task.id)?);
            let id = format!("p{}", plans.len() + 1);
            let payload = json!({ "toolId": tool_id, "plan": id, "nodes": nodes });
            self.record(&task.id, Some(turn), "plan.declared", payload)?;
            id
        };
        let plans = self.advance_plans(task, turn, tool_id)?;
        let report: Vec<String> = plans
            .iter()
            .filter(|p| p.id == id)
            .map(PlanView::lines)
            .collect();
        let instructions = "Call `wait`: the next tasks start while you wait, as those they come after are done. Then read each `result`.";
        Ok((
            format!("Plan {id} declared.\n{}\n{instructions}", report.join("\n")),
            Vec::new(),
        ))
    }

    /// The nodes of `input`, when they make a plan this task may run now.
    fn checked_plan(&self, task: &Task, input: &Value) -> Result<Vec<PlanNode>, Refusal> {
        let source = task.workers.clone().expect("checked by the turn");
        crate::harness::workers::check_coordinator(task)
            .map_err(|e| Refusal::Model(e.replace("spawn_task", "plan_tasks")))?;
        let declare: Declare = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("plan_tasks: invalid input: {e}")))?;
        // One plan at a time: a second one would start again what the first still runs.
        for plan in self.current_plans(task)? {
            if !plan.over() {
                return Err(Refusal::Model(format!(
                    "plan_tasks: the plan {} is not over: call `wait` to carry it on, and tell the user about the \
tasks that wait for them.\n{}",
                    plan.id,
                    plan.lines()
                )));
            }
        }
        if task
            .system
            .as_ref()
            .is_some_and(|system| system.manifest.delegation.max_running == Some(0))
        {
            return Err(Refusal::Model(
                "plan_tasks: this system permits no running workers".into(),
            ));
        }
        let max_workers = task
            .system
            .as_ref()
            .and_then(|system| system.manifest.delegation.max_workers)
            .unwrap_or(MAX_WORKERS);
        let room = max_workers.saturating_sub(self.workers_of(&task.id)?.len());
        let nodes = graph::check(declare.tasks, room).map_err(Refusal::Model)?;
        // An agent or an engine that does not exist stops the plan now, not halfway.
        for node in &nodes {
            launch(task, source.as_ref(), &spawn_of(node, String::new())).map_err(|e| {
                Refusal::Model(format!(
                    "{} (task `{}`)",
                    e.replace("spawn_task", "plan_tasks"),
                    node.id
                ))
            })?;
        }
        Ok(nodes)
    }

    /// The plans of `task` with each started node read now from its worker, nothing
    /// journaled: what `plan_tasks` checks before a new plan. A retired plan never
    /// starts anything again, so it does not hold a new one back.
    fn current_plans(&self, task: &Task) -> Result<Vec<PlanView>, HarnessError> {
        let source = task.workers.clone().expect("checked by the turn");
        let mut plans = replayed(&self.events_of(&task.id)?);
        plans.retain(|plan| !plan.retired);
        for view in plans.iter_mut().flat_map(|plan| plan.view.nodes.iter_mut()) {
            if let Some(worker) = &view.task {
                let events = self.events_of(worker)?;
                let state = source.state(worker);
                view.state = worker_node_state(&events, &state);
            }
        }
        Ok(plan_views(plans))
    }

    /// Carries the plans of `task` on: journals (`plan.node`) each started node whose
    /// state changed, then starts the nodes whose dependencies are done, while fewer
    /// than [`MAX_RUNNING_WORKERS`] work. A node starts once: a node whose start fails
    /// before its task exists is failed for good, never tried again. A retired plan is
    /// returned as replayed and never advanced.
    pub(in crate::harness) fn advance_plans(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
    ) -> Result<Vec<PlanView>, Refusal> {
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if replay(&self.events_of(&task.id)?).is_empty() {
            return Ok(Vec::new());
        }
        let _file_lock =
            coordinator_file_lock(&self.config.data_dir, &task.id).map_err(Refusal::Model)?;
        let source = task.workers.clone().expect("checked by the turn");
        let coordinator_events = self.events_of(&task.id)?;
        crate::harness::assembly_recovery::ensure_resolved(&coordinator_events)?;
        let mut plans = replayed(&coordinator_events);
        for plan in plans.iter_mut().filter(|plan| !plan.retired) {
            for view in &mut plan.view.nodes {
                if view.state == NodeState::Uncertain && view.task.is_none() {
                    let created = self
                        .journal
                        .kinds_since(0, &["task.created"])
                        .map_err(HarnessError::from)?
                        .iter()
                        .any(|event| {
                            let worker = &event.payload["worker"];
                            worker["coordinator"] == task.id.as_str()
                                && worker["plan"] == plan.view.id.as_str()
                                && worker["node"] == view.node.id.as_str()
                        });
                    if created {
                        // Its task exists: the ordinary ready path adopts it.
                        view.state = NodeState::Pending;
                    }
                }
                let Some(worker) = view.task.clone() else {
                    continue;
                };
                let events = self.events_of(&worker)?;
                let state = source.state(&worker);
                let now = worker_node_state(&events, &state);
                if now != view.state {
                    let payload = now.payload(&plan.view.id, &view.node.id, Some(&worker));
                    self.record(&task.id, Some(turn), "plan.node", payload)?;
                    view.state = now;
                }
            }
        }
        // The user interrupted this turn: its workers were stopped, which freed their
        // places; nothing of the plan starts until the next turn (DEV-ESC-116).
        if plan_stopped(task) || plan_paused(&coordinator_events) {
            return Ok(plan_views(plans));
        }
        let mut working = self
            .workers_of(&task.id)?
            .iter()
            .filter(|w| source.state(&w.task) == WorkerState::Working)
            .count();
        let max_running = task
            .system
            .as_ref()
            .and_then(|system| system.manifest.delegation.max_running)
            .unwrap_or(MAX_RUNNING_WORKERS);
        for p in 0..plans.len() {
            if plans[p].retired {
                continue;
            }
            for i in plans[p].view.ready() {
                if working >= max_running || plan_stopped(task) {
                    return Ok(plan_views(plans));
                }
                let note = self.after_note(&plans[p], i)?;
                let spawn = spawn_of(&plans[p].view.nodes[i].node, note);
                let (plan, node) = (
                    plans[p].view.id.clone(),
                    plans[p].view.nodes[i].node.id.clone(),
                );
                // Claim before the worker can create a worktree or start an engine.
                // Another host or a restart may observe this intent, but must never
                // infer that a missing task means it is safe to launch a replacement.
                let digest = format!("{:x}", Sha256::digest(format!("{plan}\0{node}").as_bytes()));
                let mut claim = json!({"plan":plan, "node":node, "attempt":1});
                if let Some(values) = self.secret_values(&task.id) {
                    values.sanitize_value(&mut claim);
                }
                let (intent, claimed) = self
                    .journal
                    .claim_plan_node(&task.id, turn, &digest, claim)
                    .map_err(HarnessError::from)?;
                if claimed {
                    self.transcripts.append(&self.journal, &intent);
                    self.sink.publish(&intent);
                } else {
                    let created = self
                        .journal
                        .kinds_since(0, &["task.created"])
                        .map_err(HarnessError::from)?
                        .iter()
                        .any(|event| {
                            let worker = &event.payload["worker"];
                            worker["coordinator"] == task.id.as_str()
                                && worker["plan"] == plan.as_str()
                                && worker["node"] == node.as_str()
                        });
                    if !created {
                        return Err(Refusal::Model(format!(
                            "plan_tasks: the attempt for `{node}` has an unresolved launch intent; \
inspect and reconcile that attempt before starting a replacement"
                        )));
                    }
                }
                let slot = PlanSlot {
                    plan: &plan,
                    node: &node,
                    recover_only: !claimed,
                };
                let (worker, state) =
                    match self.start_worker(task, turn, tool_id, &spawn, Some(slot)) {
                        Ok(started) if started.recovered || started.stopped => {
                            let events = self.events_of(&started.id)?;
                            let live = source.state(&started.id);
                            let state = worker_node_state(&events, &live);
                            (Some(started.id), state)
                        }
                        Ok(started) => (Some(started.id), NodeState::Working),
                        Err(Refusal::Model(error)) => (None, NodeState::Failed { error }),
                        Err(error) => return Err(error),
                    };
                if state == NodeState::Working {
                    working += 1;
                }
                let payload = state.payload(&plan, &node, worker.as_deref());
                self.record(&task.id, Some(turn), "plan.node", payload)?;
                let view = &mut plans[p].view.nodes[i];
                view.task = worker;
                view.state = state;
            }
        }
        Ok(plan_views(plans))
    }

    /// For a node that comes after others: where their changes are, which its own copy
    /// of the repository does not hold.
    fn after_note(&self, plan: &ReplayedPlan, i: usize) -> Result<String, HarnessError> {
        let mut lines = Vec::new();
        for dep in &plan.view.nodes[i].node.after {
            let Some(view) = plan.view.nodes.iter().find(|n| &n.node.id == dep) else {
                continue;
            };
            let events = match &view.task {
                Some(worker) => self.events_of(worker)?,
                None => Vec::new(),
            };
            let base = crate::harness::rebase::task_base(&events);
            let last = events
                .iter()
                .rev()
                .filter(|e| e.kind == "checkpoint.created" || e.kind == "task.rebased")
                .find_map(|e| e.payload["commit"].as_str().map(str::to_owned));
            let change = match (base.as_deref(), last.as_deref()) {
                (Some(base), Some(last)) if base != last => format!("`git diff {base} {last}`"),
                _ => "no change".to_owned(),
            };
            lines.push(format!(
                "- {} · {}: {change}",
                view.node.id, view.node.title
            ));
        }
        if lines.is_empty() {
            return Ok(String::new());
        }
        Ok(format!(
            "This task comes after other tasks of the same plan, done by other workers in their own copies of the \
repository. Their changes are not in your copy; their commits are in this repository, so git shows each one in \
your kernel:\n{}",
            lines.join("\n")
        ))
    }
}

fn plan_views(plans: Vec<ReplayedPlan>) -> Vec<PlanView> {
    plans.into_iter().map(|plan| plan.view).collect()
}

fn plan_stopped(task: &Task) -> bool {
    task.turn_control.interrupted() || task.turn_control.stopped().is_some()
}

fn plan_paused(events: &[orcharness_kernel_store::journal::Event]) -> bool {
    events
        .iter()
        .rev()
        .find_map(|event| match event.kind.as_str() {
            "plan.paused" => Some(true),
            "plan.resumed" => Some(false),
            _ => None,
        })
        .unwrap_or(false)
}

/// The worker of a node: its prompt, then `after`, what it comes after.
pub(super) fn spawn_of(node: &PlanNode, after: String) -> Spawn {
    let prompt = match after.is_empty() {
        true => node.prompt.clone(),
        false => format!("{}\n\n{after}", node.prompt),
    };
    Spawn {
        agent: node.agent.clone(),
        engine: node.engine.clone(),
        title: node.title.clone(),
        prompt,
        model: node.model.clone(),
        base: None,
    }
}

#[cfg(test)]
mod admission_tests {
    use super::{coordinator_file_lock, coordinator_lock};
    use std::sync::Arc;

    #[test]
    fn concurrent_triggers_share_only_their_coordinators_lock() {
        let first = coordinator_lock("coordinator-a");
        let same = coordinator_lock("coordinator-a");
        let other = coordinator_lock("coordinator-b");
        assert!(Arc::ptr_eq(&first, &same));
        assert!(!Arc::ptr_eq(&first, &other));
        let held = first.lock().unwrap();
        assert!(same.try_lock().is_err());
        assert!(other.try_lock().is_ok());
        drop(held);
        assert!(same.try_lock().is_ok());
    }

    #[test]
    fn independent_host_handles_serialize_only_the_same_coordinator() {
        let dir = tempfile::tempdir().unwrap();
        let first = coordinator_file_lock(dir.path(), "a").unwrap();
        assert!(coordinator_file_lock(dir.path(), "a").is_err());
        assert!(coordinator_file_lock(dir.path(), "b").is_ok());
        drop(first);
        assert!(coordinator_file_lock(dir.path(), "a").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_plan_lock_is_never_followed() {
        use sha2::{Digest, Sha256};
        let dir = tempfile::tempdir().unwrap();
        let locks = dir.path().join("plan-locks");
        std::fs::create_dir(&locks).unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, "keep").unwrap();
        let name = format!("{:x}.lock", Sha256::digest(b"a"));
        std::os::unix::fs::symlink(&target, locks.join(name)).unwrap();
        assert!(coordinator_file_lock(dir.path(), "a").is_err());
        assert_eq!(std::fs::read_to_string(target).unwrap(), "keep");
    }
}
