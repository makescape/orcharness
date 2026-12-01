//! `plan_tasks`, and the plan carried on: the transitions of its started nodes
//! journaled as they are seen, and the nodes whose dependencies are done started
//! as workers, within the limits of workers.
use super::automatic::{completed_attempt, AutomaticPlan};
use super::combine::Combine;
use super::graph::{self, PlanNode};
use super::replay::{
    replay, replay_with_evidence, worker_node_state, NodeState, PlanView, ReplayedPlan,
};
use crate::engine_tools::{MAX_RUNNING_WORKERS, MAX_WORKERS};
use crate::flags::Flag;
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

pub(super) fn coordinator_lock(id: &str) -> Arc<Mutex<()>> {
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
pub(super) fn coordinator_file_lock(
    data: &std::path::Path,
    id: &str,
) -> Result<std::fs::File, String> {
    let directory = data.join("plan-locks");
    if std::fs::symlink_metadata(&directory).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("dossier des verrous de plans remplacé par un lien".into());
    }
    termorcharness_platform::private_dir(&directory).map_err(|error| error.to_string())?;
    let path = directory.join(format!("{:x}.lock", Sha256::digest(id.as_bytes())));
    if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
        return Err("verrou de plan remplacé par un lien".into());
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
    let file = termorcharness_platform::private_file(&mut options)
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
            return Err("verrou de plan remplacé par un lien".into());
        }
    }
    // Another host, or a child between fork and exec, can briefly retain the
    // lock even after this process released its local mutex. Retry only a
    // bounded interval; a stuck host remains an explicit, recoverable hold.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(error) => {
                return Err(format!(
                    "admission de plan déjà en cours ou verrou indisponible : {error}"
                ))
            }
        }
    }
    Ok(file)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declare {
    tasks: Vec<PlanNode>,
}

impl Harness {
    /// Coordinate authority changes with every admission of this plan.
    pub(in crate::harness) fn with_plan_lock<T>(
        &self,
        task_id: &str,
        operation: impl FnOnce() -> Result<T, HarnessError>,
    ) -> Result<T, HarnessError> {
        let lock = coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file =
            coordinator_file_lock(&self.config.data_dir, task_id).map_err(HarnessError::Plan)?;
        operation()
    }

    pub fn plan_is_paused(&self, task_id: &str) -> Result<bool, HarnessError> {
        Ok(plan_paused(&self.events_of(task_id)?))
    }

    /// Pause or resume admissions for a coordinator. The event is written while
    /// holding the same lock as declaration and worker admission.
    pub fn set_plan_paused(&self, task_id: &str, paused: bool) -> Result<(), HarnessError> {
        let lock = coordinator_lock(task_id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _file_lock =
            coordinator_file_lock(&self.config.data_dir, task_id).map_err(HarnessError::Plan)?;
        let events = self.events_of(task_id)?;
        if replay(&events).is_empty() {
            return Err(HarnessError::Plan("aucun plan pour cette tâche".into()));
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
            let mut payload = json!({ "toolId": tool_id, "plan": id, "nodes": nodes });
            if self.plan_auto_advance_enabled() {
                let automatic = self.prepare_automatic_plan(task, &id, &nodes)?;
                payload["automatic"] = json!(automatic);
            }
            self.record(&task.id, Some(turn), "plan.declared", payload)?;
            id
        };
        let plans = self.advance_plans(task, turn, tool_id)?;
        let report: Vec<String> = plans
            .iter()
            .filter(|p| p.id == id)
            .map(PlanView::lines)
            .collect();
        let instructions = if self.plan_auto_advance_enabled() {
            "The harness starts the next tasks as their dependencies finish. Use `wait` to see states and `result` to read a worker's output."
        } else {
            "Call `wait`: the next tasks start while you wait, as those they come after are done. Then read each `result`."
        };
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
        // Flag off, the field does not exist: the whole plan is refused, saying why.
        if !self.config.flags.on(Flag::PlanCombine) {
            let tasks = input["tasks"].as_array().map_or(&[][..], Vec::as_slice);
            if let Some(node) = tasks.iter().find(|t| t.get("combine").is_some()) {
                return Err(Refusal::Model(format!(
                    "plan_tasks: the task `{}` sets `combine`, which needs the experimental flag `{}`, off on \
this machine: declare the plan without `combine`, or ask the user to turn the flag on",
                    node["id"].as_str().unwrap_or("?"),
                    Flag::PlanCombine.name()
                )));
            }
        }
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
    /// journaled: what `plan_tasks` checks before a new plan.
    fn current_plans(&self, task: &Task) -> Result<Vec<PlanView>, HarnessError> {
        let source = task.workers.clone().expect("checked by the turn");
        let events = self.events_of(&task.id)?;
        let mut plans = replay_with_evidence(&events);
        super::validate_automatic_graphs(&events, &plans).map_err(HarnessError::Plan)?;
        for view in plans
            .iter_mut()
            .filter(|plan| plan.automatic.is_none())
            .flat_map(|plan| plan.view.nodes.iter_mut())
        {
            if let Some(worker) = &view.task {
                let events = self.events_of(worker)?;
                let state = self.worker_state_now(&events, source.state(worker));
                view.state = worker_node_state(&events, &state);
            }
        }
        Ok(plan_views(plans))
    }

    /// Reconcile recorded completions and admit ready work without an engine turn.
    /// The host calls this on the thread that owns the coordinator's task.
    pub fn advance_automatic_plans(&self, task: &Task) -> Result<(), HarnessError> {
        if self.plan_auto_advance_enabled() && task.workers.is_some() {
            self.advance_plans_from(task, task.turn, "plan.auto-advance", true)
                .map_err(|error| match error {
                    Refusal::Model(reason) => HarnessError::Plan(reason),
                    Refusal::Harness(error) => error,
                })?;
        }
        Ok(())
    }

    /// Explicit resume may clear the preceding interrupt, after the coordinator
    /// has returned from the turn that observed it. A closed or revoked task stays stopped.
    pub fn resume_automatic_plans(&self, task: &Task) -> Result<(), HarnessError> {
        if !self.plan_auto_advance_enabled()
            || task.workers.is_none()
            || plan_paused(&self.events_of(&task.id)?)
        {
            return Ok(());
        }
        if task.turn_control.stopped().is_some() {
            return Ok(());
        }
        if let Some(binding) = task.system_binding() {
            self.check_system_active(Some(&task.id), binding)?;
        }
        task.turn_control.reset();
        self.advance_automatic_plans(task)
    }

    /// Carries the plans of `task` on: journals (`plan.node`) each started node whose
    /// state changed, then starts the nodes whose dependencies are done, while fewer
    /// than [`MAX_RUNNING_WORKERS`] work. A node starts once: a node whose start fails
    /// before its task exists is failed for good, never tried again.
    pub(in crate::harness) fn advance_plans(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
    ) -> Result<Vec<PlanView>, Refusal> {
        self.advance_plans_from(task, turn, tool_id, false)
    }

    fn advance_plans_from(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        automatic_only: bool,
    ) -> Result<Vec<PlanView>, Refusal> {
        let lock = coordinator_lock(&task.id);
        let _coordinator = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let initial = self.events_of(&task.id)?;
        let initial_plans = replay_with_evidence(&initial);
        super::validate_automatic_graphs(&initial, &initial_plans).map_err(Refusal::Model)?;
        if initial_plans.is_empty() {
            return Ok(Vec::new());
        }
        let _file_lock =
            coordinator_file_lock(&self.config.data_dir, &task.id).map_err(Refusal::Model)?;
        let source = task.workers.clone().expect("checked by the turn");
        let mut coordinator_events = self.events_of(&task.id)?;
        crate::harness::assembly_recovery::ensure_resolved(&coordinator_events)?;
        super::validate_automatic_graphs(
            &coordinator_events,
            &replay_with_evidence(&coordinator_events),
        )
        .map_err(Refusal::Model)?;
        if self.settle_plan_revisions(task, &coordinator_events)? {
            coordinator_events = self.events_of(&task.id)?;
        }
        let mut plans = replay_with_evidence(&coordinator_events);
        super::validate_automatic_graphs(&coordinator_events, &plans).map_err(Refusal::Model)?;
        if automatic_only {
            plans.retain(|plan| plan.automatic.is_some());
        }
        if plans.is_empty() {
            return Ok(plan_views(plans));
        }
        for plan in &mut plans {
            for view in &mut plan.view.nodes {
                let intent_seq = plan.intents.get(&view.node.id).copied();
                if view.state == NodeState::Uncertain && view.task.is_none() {
                    let creations = self
                        .journal
                        .kinds_since(0, &["task.created"])
                        .map_err(HarnessError::from)?;
                    let mut created = creations.iter().filter(|event| {
                        let worker = &event.payload["worker"];
                        worker["coordinator"] == task.id.as_str()
                            && worker["plan"] == plan.view.id.as_str()
                            && worker["node"] == view.node.id.as_str()
                            && (plan.automatic.is_none()
                                || intent_seq.is_some_and(|seq| {
                                    event.seq > seq
                                        && worker["attempt"] == 1
                                        && worker["intentSeq"].as_i64() == Some(seq)
                                }))
                    });
                    if let Some(worker) = created.next() {
                        if plan.automatic.is_none() {
                            // Legacy plans adopt while advancing the ordinary ready path.
                            view.state = NodeState::Pending;
                        } else if created.next().is_none() {
                            let events = self.events_of(&worker.task_id)?;
                            self.adopt_worker(task, turn, tool_id, &worker.task_id, &events)?;
                            view.task = Some(worker.task_id.clone());
                            view.state = NodeState::Working;
                        }
                    }
                }
                let Some(worker) = view.task.clone() else {
                    continue;
                };
                if plan.accepted.contains_key(&view.node.id) {
                    continue;
                }
                let events = self.events_of(&worker)?;
                let state = self.worker_state_now(&events, source.state(&worker));
                let mut now = worker_node_state(&events, &state);
                if plan.automatic.is_some() {
                    if let Some(accepted) = intent_seq.and_then(|seq| {
                        completed_attempt(&events, &task.id, &plan.view.id, &view.node.id, seq)
                    }) {
                        task.worktree
                            .pin_plan_commit(&task.id, &accepted.base)
                            .map_err(HarnessError::from)?;
                        task.worktree
                            .pin_plan_commit(&task.id, &accepted.commit)
                            .map_err(HarnessError::from)?;
                        if view.node.combine {
                            let combined = events
                                .iter()
                                .find(|event| event.kind == "task.created")
                                .and_then(|event| {
                                    event.payload["worker"]["combine"]["commit"].as_str()
                                })
                                .ok_or_else(|| {
                                    Refusal::Model(format!(
                                        "le checkpoint combiné de {} est absent",
                                        view.node.id
                                    ))
                                })?;
                            task.worktree
                                .pin_plan_commit(&task.id, combined)
                                .map_err(HarnessError::from)?;
                        }
                        let mut payload =
                            NodeState::Done.payload(&plan.view.id, &view.node.id, Some(&worker));
                        payload["accepted"] = json!(accepted);
                        self.record(&task.id, Some(turn), "plan.node", payload)?;
                        view.state = NodeState::Done;
                        plan.accepted.insert(view.node.id.clone(), accepted);
                        continue;
                    } else if now == NodeState::Done {
                        now = NodeState::Failed {
                            error: "le travailleur n'a pas de checkpoint vérifiable pour cette tentative".into(),
                        };
                    }
                }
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
            let automatic = plans[p]
                .automatic
                .as_ref()
                .map(|payload| serde_json::from_value::<AutomaticPlan>(payload.clone()))
                .transpose()
                .map_err(|error| Refusal::Model(format!("autorité du plan illisible : {error}")))?;
            for i in plans[p].view.ready() {
                if working >= max_running || plan_stopped(task) {
                    return Ok(plan_views(plans));
                }
                let route = if let Some(automatic) = &automatic {
                    let events = self.events_of(&task.id)?;
                    match self.check_automatic_step(task, &events, automatic, &plans[p], i) {
                        Ok(route) => Some(route),
                        Err(error) => {
                            let plan = &plans[p].view.id;
                            let node = &plans[p].view.nodes[i].node.id;
                            let reason = error.to_string();
                            let same_hold = events
                                .iter()
                                .rev()
                                .find(|event| {
                                    event.kind == "plan.held"
                                        && event.payload["plan"] == *plan
                                        && event.payload["node"] == *node
                                })
                                .is_some_and(|event| event.payload["reason"] == reason);
                            if !same_hold {
                                self.record(
                                    &task.id,
                                    Some(turn),
                                    "plan.held",
                                    json!({"plan": plan, "node": node, "reason": reason,
                                        "signal":"pre-admission check failed",
                                        "scope":{"plan":plan,"node":node},
                                        "expectedEvidence":"resolve the reported block and retry"}),
                                )?;
                            }
                            if matches!(error, HarnessError::Journal(_)) {
                                return Err(error.into());
                            }
                            if !automatic_only && matches!(error, HarnessError::Budget(_)) {
                                // While the coordinator's turn is still open an authorized
                                // plan can wait for settled accounting before starting work.
                                return Ok(plan_views(plans));
                            }
                            return Err(Refusal::Model(reason));
                        }
                    }
                } else {
                    None
                };
                // Read now, used only if its task is created now: never combined twice.
                let combine = match plans[p].view.nodes[i].node.combine {
                    false => None,
                    true if !self.config.flags.on(Flag::PlanCombine) => {
                        Some(Combine::refused(format!(
                            "combine: the experimental flag `{}` is now off on this machine, so this task \
cannot start from the changes it comes after",
                            Flag::PlanCombine.name()
                        )))
                    }
                    true => Some(self.combine_of(&plans[p], i)?),
                };
                let mut note = match &combine {
                    Some(combine) => combine.note(),
                    None => self.after_note(&plans[p], i)?,
                };
                let node = &plans[p].view.nodes[i].node;
                if let Some(revision) = plans[p].revised_nodes.get(&node.id) {
                    note = format!("{note}\n\n{}", revision.instructions());
                }
                let mut spawn = spawn_of(node, note);
                if let Some(automatic) = &automatic {
                    spawn.base = Some(automatic.base.clone());
                }
                let (plan, node) = (
                    plans[p].view.id.clone(),
                    plans[p].view.nodes[i].node.id.clone(),
                );
                // Incomplete or exhausted shared accounting is a hold, not a
                // permanently failed node and not a consumed launch attempt.
                self.pool_left(&task.id)
                    .map_err(|error| Refusal::Model(error.to_string()))?;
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
                    if automatic.is_some() {
                        let dependencies: Vec<_> = plans[p].view.nodes[i].node.after.iter()
                            .filter_map(|id| plans[p].accepted.get(id).map(|accepted| json!({"node":id,"commit":accepted.commit,"intentSeq":accepted.intent_seq})))
                            .collect();
                        self.record(&task.id, Some(turn), "orchestration.decision", json!({
                            "decision":"advance", "signal":"authorized step with accepted dependencies",
                            "scope":{"plan":plan,"node":node}, "dependencies":dependencies,
                            "expectedEvidence":"one admitted attempt linked to these immutable checkpoints",
                            "intentSeq":intent.seq
                        }))?;
                    }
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
                    route,
                    intent_seq: automatic.as_ref().map(|_| intent.seq),
                    combine: combine.as_ref(),
                };
                let (worker, state) =
                    match self.start_worker(task, turn, tool_id, &spawn, Some(slot)) {
                        Ok(started) if started.recovered || started.stopped => {
                            let events = self.events_of(&started.id)?;
                            let live = self.worker_state_now(&events, source.state(&started.id));
                            let mut state = worker_node_state(&events, &live);
                            if automatic.is_some() && state == NodeState::Done {
                                state = NodeState::Uncertain;
                            }
                            (Some(started.id), state)
                        }
                        Ok(started) => (Some(started.id), NodeState::Working),
                        Err(Refusal::Model(error)) if automatic.is_some() => {
                            let registrations = self
                                .journal
                                .kinds_since(0, &["task.created"])
                                .map_err(HarnessError::from)?;
                            let mut matching = registrations.iter().filter(|event| {
                                let worker = &event.payload["worker"];
                                worker["coordinator"] == task.id.as_str()
                                    && worker["plan"] == plan.as_str()
                                    && worker["node"] == node.as_str()
                                    && worker["attempt"] == 1
                                    && event.seq > intent.seq
                                    && worker["intentSeq"].as_i64() == Some(intent.seq)
                            });
                            let failed = || NodeState::Failed { error };
                            match (matching.next(), matching.next()) {
                                (Some(registered), None) => {
                                    let worker = &registered.task_id;
                                    if !self
                                        .workers_of(&task.id)?
                                        .iter()
                                        .any(|rec| &rec.task == worker)
                                    {
                                        let events = self.events_of(worker)?;
                                        self.adopt_worker(task, turn, tool_id, worker, &events)?;
                                    }
                                    (Some(worker.clone()), NodeState::Uncertain)
                                }
                                (None, _)
                                    if combine.as_ref().and_then(Combine::conflict).is_some() =>
                                {
                                    (None, failed())
                                }
                                _ => (None, NodeState::Uncertain),
                            }
                        }
                        Err(Refusal::Model(error)) => (None, NodeState::Failed { error }),
                        Err(error) => return Err(error),
                    };
                if state == NodeState::Working {
                    working += 1;
                }
                let mut payload = state.payload(&plan, &node, worker.as_deref());
                if let Some(conflict) = combine.as_ref().and_then(Combine::conflict) {
                    payload["conflict"] = conflict;
                }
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
            let (base, last) = if let Some(accepted) = plan.accepted.get(dep) {
                (Some(accepted.base.clone()), Some(accepted.commit.clone()))
            } else {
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
                (base, last)
            };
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

fn plan_paused(events: &[termorcharness_store::journal::Event]) -> bool {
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
        project: None,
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
