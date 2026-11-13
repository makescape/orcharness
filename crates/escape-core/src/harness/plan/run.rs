//! `plan_tasks`, and the plan carried on: the transitions of its started nodes
//! journaled as they are seen, and the nodes whose dependencies are done started
//! as workers, within the limits of workers.
use super::combine::Combine;
use super::graph::{self, PlanNode};
use super::replay::{replay, worker_node_state, NodeState, PlanView};
use crate::engine_tools::{MAX_RUNNING_WORKERS, MAX_WORKERS};
use crate::flags::Flag;
use crate::harness::workers::{launch, PlanSlot, Refusal, Spawn, WorkerState};
use crate::harness::{Harness, HarnessError, Task};
use crate::taint::TaintSource;
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Declare {
    tasks: Vec<PlanNode>,
}

impl Harness {
    /// `plan_tasks`: checks the plan whole, journals it (`plan.declared`), then starts
    /// the tasks that wait for nothing. A refusal is journaled (`plan.refused`).
    pub(in crate::harness) fn declare_plan(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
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
        self.record(
            &task.id,
            Some(turn),
            "plan.declared",
            json!({ "toolId": tool_id, "plan": id, "nodes": nodes }),
        )?;
        let plans = self.advance_plans(task, turn, tool_id)?;
        let report: Vec<String> = plans
            .iter()
            .filter(|p| p.id == id)
            .map(PlanView::lines)
            .collect();
        Ok((
            format!(
                "Plan {id} declared.\n{}\nCall `wait`: the next tasks start while you wait, as those they come \
after are done. Then read each `result`.",
                report.join("\n")
            ),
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
        let room = MAX_WORKERS.saturating_sub(self.workers_of(&task.id)?.len());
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
        let mut plans = replay(&self.events_of(&task.id)?);
        for view in plans.iter_mut().flat_map(|p| p.nodes.iter_mut()) {
            if let Some(worker) = &view.task {
                let events = self.events_of(worker)?;
                view.state = worker_node_state(&events, &source.state(worker));
            }
        }
        Ok(plans)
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
        let source = task.workers.clone().expect("checked by the turn");
        let mut plans = replay(&self.events_of(&task.id)?);
        if plans.is_empty() {
            return Ok(plans);
        }
        for plan in &mut plans {
            for view in &mut plan.nodes {
                let Some(worker) = view.task.clone() else {
                    continue;
                };
                let events = self.events_of(&worker)?;
                let now = worker_node_state(&events, &source.state(&worker));
                if now != view.state {
                    let payload = now.payload(&plan.id, &view.node.id, Some(&worker));
                    self.record(&task.id, Some(turn), "plan.node", payload)?;
                    view.state = now;
                }
            }
        }
        let mut working = self
            .workers_of(&task.id)?
            .iter()
            .filter(|w| source.state(&w.task) == WorkerState::Working)
            .count();
        for p in 0..plans.len() {
            for i in plans[p].ready() {
                if working >= MAX_RUNNING_WORKERS {
                    return Ok(plans);
                }
                // Read now, used only if its task is created now: never combined twice.
                let combine = match plans[p].nodes[i].node.combine {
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
                let note = match &combine {
                    Some(combine) => combine.note(),
                    None => self.after_note(&plans[p], i)?,
                };
                let spawn = spawn_of(&plans[p].nodes[i].node, note);
                let (plan, node) = (plans[p].id.clone(), plans[p].nodes[i].node.id.clone());
                let slot = PlanSlot {
                    plan: &plan,
                    node: &node,
                    combine: combine.as_ref(),
                };
                let (worker, state) =
                    match self.start_worker(task, turn, tool_id, &spawn, Some(slot)) {
                        Ok(started) if started.recovered => {
                            let events = self.events_of(&started.id)?;
                            let state = worker_node_state(&events, &source.state(&started.id));
                            (Some(started.id), state)
                        }
                        Ok(started) => (Some(started.id), NodeState::Working),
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
                let view = &mut plans[p].nodes[i];
                view.task = worker;
                view.state = state;
            }
        }
        Ok(plans)
    }

    /// For a node that comes after others: where their changes are, which its own copy
    /// of the repository does not hold.
    fn after_note(&self, plan: &PlanView, i: usize) -> Result<String, HarnessError> {
        let mut lines = Vec::new();
        for dep in &plan.nodes[i].node.after {
            let Some(view) = plan.nodes.iter().find(|n| &n.node.id == dep) else {
                continue;
            };
            let events = match &view.task {
                Some(worker) => self.events_of(worker)?,
                None => Vec::new(),
            };
            // `task.created.base`, unless a rebase moved it since.
            let base = crate::harness::rebase::task_base(&events);
            let last = events
                .iter()
                .rev()
                .filter(|e| e.kind == "checkpoint.created" || e.kind == "task.rebased")
                .find_map(|e| e.payload["commit"].as_str());
            let change = match (base.as_deref(), last) {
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

/// The worker of a node: its prompt, then `after`, what it comes after.
fn spawn_of(node: &PlanNode, after: String) -> Spawn {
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
