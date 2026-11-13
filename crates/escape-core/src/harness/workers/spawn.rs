//! `spawn_task`: a worker, checked before anything is created, then its task on a
//! worktree of the coordinator's repository and its session. A node of a plan
//! (DEV-ESC-72) starts the same way, its plan and node kept with it.
use super::{Refusal, WorkerSource, WorkerStart, WorkerState};
use crate::engine::{ModelChoice, WORKER_NOTE};
use crate::engine_tools::{MAX_RUNNING_WORKERS, MAX_WORKERS};
use crate::harness::{Harness, HarnessError, Identity, Task};
use crate::taint::TaintSource;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

/// Shown to the user in the sidebar: a few words.
const TITLE_LIMIT: usize = 80;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::harness) struct Spawn {
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub engine: Option<String>,
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub base: Option<String>,
}

/// Said to a declared agent working as a worker, before its own instructions.
const DECLARED_NOTE: &str =
    "The user declared you as the agent `{name}`. Your instructions follow; where they \
differ from the above, they win.";

/// What a worker runs on and with, once its spawn is resolved.
pub(in crate::harness) struct Launch {
    engine: String,
    choice: ModelChoice,
    /// The choice is the coordinator's own model or effort ([`Task::inherited_model`]),
    /// journaled as `modelInherited`.
    inherited: bool,
    notes: String,
    /// The declared agent's profile, for `worker.spawned`; `None` for a bare engine.
    profile: Option<Value>,
}

/// The node of a plan a worker runs (DEV-ESC-72), kept in its `task.created` and in
/// `worker.spawned`: a node starts once, and a restart finds which task is its.
#[derive(Debug, Clone, Copy)]
pub(in crate::harness) struct PlanSlot<'a> {
    pub plan: &'a str,
    pub node: &'a str,
    /// A node that combines (flag `plan.combine`): what its worker starts from.
    pub combine: Option<&'a crate::harness::plan::combine::Combine>,
}

/// A worker started, or found again for its node after a stop in the middle of its start.
pub(in crate::harness) struct Started {
    pub id: String,
    pub engine: String,
    pub base: String,
    /// Its task existed already (created, its start never journaled): not started again.
    pub recovered: bool,
}

impl Harness {
    pub(super) fn spawn_task(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(String, Vec<TaintSource>), Refusal> {
        let spawn: Spawn = serde_json::from_value(input.clone())
            .map_err(|e| Refusal::Model(format!("spawn_task: invalid input: {e}")))?;
        let started = self.start_worker(task, turn, tool_id, &spawn, None)?;
        let base = &started.base;
        let short = &base[..base.len().min(12)];
        Ok((
            format!(
                "Worker {} started on {} from commit {short}: {}. It works in the background; call \
`wait` to know when it is done, then `result` to read its report and diff.",
                started.id,
                started.engine,
                one_line(&spawn.title)
            ),
            Vec::new(),
        ))
    }

    /// Checks `spawn`, creates the worker's task on a worktree of the coordinator's
    /// repository and starts its session. `slot`: the node of a plan it runs.
    pub(in crate::harness) fn start_worker(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        spawn: &Spawn,
        slot: Option<PlanSlot>,
    ) -> Result<Started, Refusal> {
        let source = task.workers.clone().expect("checked by the turn");
        let refuse = |reason: String| Err(Refusal::Model(reason));
        check_coordinator(task).map_err(Refusal::Model)?;
        let title = one_line(&spawn.title);
        if title.is_empty() || spawn.prompt.trim().is_empty() {
            return refuse("spawn_task: `title` and `prompt` cannot be empty".into());
        }
        let workers = self.workers_of(&task.id)?;
        let id = format!("{}-w{}", task.id, workers.len() + 1);
        // Created before a stop, its start never journaled: its node's, never a second one.
        if let Some(slot) = slot {
            if let Some(started) = self.recover_worker(task, turn, tool_id, &id, slot)? {
                return Ok(started);
            }
        }
        if workers.len() >= MAX_WORKERS {
            return refuse(format!(
                "spawn_task: {MAX_WORKERS} workers already started from this session: read their results"
            ));
        }
        let working = workers
            .iter()
            .filter(|w| source.state(&w.task) == WorkerState::Working)
            .count();
        if working >= MAX_RUNNING_WORKERS {
            return refuse(format!(
                "spawn_task: {MAX_RUNNING_WORKERS} workers are working: `wait` for one to end first"
            ));
        }
        let launch = launch(task, source.as_ref(), spawn).map_err(Refusal::Model)?;
        let base = match &spawn.base {
            Some(base) => checked_base(base).map_err(Refusal::Model)?,
            // The coordinator's folder as it is now, its last changes included.
            None => task
                .worktree
                .freeze_now(
                    &format!("escape {} · base d'un travailleur", task.id),
                    &task.scratch,
                )
                .map_err(|e| Refusal::Model(format!("spawn_task: {e}")))?,
        };
        // A combining node: its files start from `base` with its dependencies' changes.
        let combined = match slot.and_then(|s| s.combine) {
            Some(combine) => Some(
                combine
                    .build(&task.worktree, &base, &task.id)
                    .map_err(Refusal::Model)?,
            ),
            None => None,
        };
        let identity = source
            .account(&launch.engine)
            .and_then(|account| {
                let instance = source.instance(&launch.engine)?;
                Ok(Identity { account, instance })
            })
            .map_err(|e| Refusal::Model(format!("spawn_task: {e}")))?;
        let mut worker = json!({
            "coordinator": task.id, "title": title, "engine": launch.engine,
            "agent": launch.profile.as_ref().map(|p| &p["name"]),
        });
        if let Some(slot) = slot {
            worker["plan"] = json!(slot.plan);
            worker["node"] = json!(slot.node);
        }
        if let Some(combined) = &combined {
            worker["combine"] = combined.journal.clone();
        }
        // Its folder in the repository, as the coordinator's: the same rules apply.
        let folder = session_folder(task);
        let mut worker_task = self
            .create_in_worktree(
                &folder,
                &id,
                (&base, combined.as_ref().map(|c| c.commit.as_str())),
                task.mode,
                identity,
                Some(worker),
            )
            .map_err(|e| Refusal::Model(format!("spawn_task: {e}")))?;
        // A budget of its own, with the coordinator's limits: what it spends is its own.
        self.set_budget(&mut worker_task, task.spend.budget().clone())?;
        // Its prompt may carry what the coordinator saw.
        if !task.taint.sources().is_empty() {
            let coordinator = TaintSource::Coordinator {
                task: task.id.clone(),
            };
            self.taint_from_start(&mut worker_task, coordinator)?;
        }
        // The changes it starts with may carry what their workers saw.
        for tainted in slot.and_then(|s| s.combine).map_or(&[][..], |c| &c.tainted) {
            let source = TaintSource::Worker {
                task: tainted.clone(),
            };
            self.taint_from_start(&mut worker_task, source)?;
        }
        let base = worker_task.worktree.base.clone();
        let mut spawned = json!({
            "toolId": tool_id, "task": id, "title": title, "engine": launch.engine,
            "model": launch.choice.model, "effort": launch.choice.effort,
            "agent": launch.profile, "base": base, "mode": task.mode, "prompt": spawn.prompt,
        });
        if launch.inherited {
            spawned["modelInherited"] = json!(true);
        }
        if let Some(slot) = slot {
            spawned["plan"] = json!(slot.plan);
            spawned["node"] = json!(slot.node);
        }
        if let Some(combined) = combined {
            spawned["combine"] = combined.journal;
        }
        self.record(&task.id, Some(turn), "worker.spawned", spawned)?;
        let start = WorkerStart {
            coordinator: task.id.clone(),
            engine: launch.engine.clone(),
            choice: launch.choice,
            notes: launch.notes,
            prompt: spawn.prompt.clone(),
        };
        if let Err(reason) = source.start(worker_task, start) {
            self.record(
                &task.id,
                Some(turn),
                "worker.stopped",
                json!({ "task": id, "title": title, "reason": reason }),
            )?;
            return refuse(format!(
                "spawn_task: the worker {id} did not start: {reason}"
            ));
        }
        Ok(Started {
            id,
            engine: launch.engine,
            base,
            recovered: false,
        })
    }

    /// The task `id` of the node `slot`, created before a stop that left its
    /// `worker.spawned` out: journaled now, and not started again (the user resumes it).
    fn recover_worker(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        id: &str,
        slot: PlanSlot,
    ) -> Result<Option<Started>, Refusal> {
        let events = self.journal.task_events(id).map_err(HarnessError::from)?;
        let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
            return Ok(None);
        };
        let worker = &created.payload["worker"];
        let ours = worker["coordinator"] == task.id.as_str()
            && worker["plan"] == slot.plan
            && worker["node"] == slot.node;
        if !ours {
            return Err(Refusal::Model(format!(
                "spawn_task: the task {id} exists already and is not this worker"
            )));
        }
        // `task.created.base`, unless a rebase moved it since.
        let base = crate::harness::rebase::task_base(&events).unwrap_or_default();
        let engine = worker["engine"].as_str().unwrap_or_default().to_owned();
        let mut spawned = json!({
            "toolId": tool_id, "task": id, "title": worker["title"], "engine": engine,
            "base": base, "mode": created.payload["permissionMode"],
            "plan": slot.plan, "node": slot.node, "recovered": true,
        });
        // What it combined, as its creation journaled it: never combined again.
        if !worker["combine"].is_null() {
            spawned["combine"] = worker["combine"].clone();
        }
        self.record(&task.id, Some(turn), "worker.spawned", spawned)?;
        Ok(Some(Started {
            id: id.to_owned(),
            engine,
            base,
            recovered: true,
        }))
    }
}

/// Why `task` cannot start workers, if it cannot.
pub(in crate::harness) fn check_coordinator(task: &Task) -> Result<(), String> {
    if task.coordinator.is_some() {
        return Err("spawn_task: a worker cannot start workers".into());
    }
    if !task.can_run_workers() {
        return Err(
            "spawn_task: this folder is not a git repository, so no worker can get a copy of it: \
do the work yourself"
                .into(),
        );
    }
    Ok(())
}

/// A title on one line, cut for the sidebar.
pub(in crate::harness) fn one_line(title: &str) -> String {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    title.chars().take(TITLE_LIMIT).collect()
}

/// The engine, model and instructions of a worker: a declared agent allowed to write,
/// a bare engine, or the coordinator's own engine. Without a model of its own, a worker
/// on the coordinator's engine runs on the coordinator's model and effort.
pub(in crate::harness) fn launch(
    task: &Task,
    source: &dyn WorkerSource,
    spawn: &Spawn,
) -> Result<Launch, String> {
    let known = source.engines();
    let withheld = source.withheld();
    let check = |engine: &str| match known.is_empty() || known.iter().any(|e| e == engine) {
        true => Ok(()),
        false if withheld.iter().any(|e| e == engine) => Err(format!(
            "spawn_task: the engine `{engine}` acts with its own tools, outside the isolated \
kernel of this session, so no worker of it starts from here; the engines are: {}",
            known.join(", ")
        )),
        false => Err(format!(
            "spawn_task: no engine `{engine}` here; the engines are: {}",
            known.join(", ")
        )),
    };
    let Some(name) = &spawn.agent else {
        let engine = spawn.engine.clone().unwrap_or_else(|| source.home_engine());
        check(&engine)?;
        let (choice, inherited) = match &spawn.model {
            Some(model) => (
                ModelChoice {
                    model: Some(model.clone()),
                    ..ModelChoice::default()
                },
                false,
            ),
            None => inherit(task, &engine, source),
        };
        return Ok(Launch {
            engine,
            choice,
            inherited,
            notes: WORKER_NOTE.to_owned(),
            profile: None,
        });
    };
    if spawn.engine.is_some() {
        return Err("spawn_task: give either `agent` or `engine`, not both".into());
    }
    let Some(agent) = task.declared_agents.find(name) else {
        let names: Vec<&str> = task
            .declared_agents
            .agents
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        if task.declared_agents.withheld.contains(name) {
            return Err(format!(
                "spawn_task: the agent `{name}` runs on an engine that acts with its own tools, \
outside the isolated kernel of this session, so no worker of it starts from here; the engines are: {}",
                known.join(", ")
            ));
        }
        return Err(match names.is_empty() {
            true => format!("spawn_task: no agent named `{name}`: none is declared"),
            false => format!(
                "spawn_task: no agent named `{name}`; the declared agents are: {}",
                names.join(", ")
            ),
        });
    };
    if agent.access != "write" {
        return Err(format!(
            "spawn_task: the agent `{name}` is declared read-only: run it with `delegate`, or give a bare `engine`"
        ));
    }
    check(&agent.runs_on.engine)?;
    let (choice, inherited) = match &spawn.model {
        Some(model) => (
            ModelChoice {
                model: Some(model.clone()),
                ..ModelChoice::default()
            },
            false,
        ),
        None if agent.runs_on.inherit => inherit(task, &agent.runs_on.engine, source),
        None => (
            ModelChoice {
                model: agent.runs_on.model.clone(),
                effort: agent.runs_on.effort.clone(),
                fast: None,
            },
            false,
        ),
    };
    let mut notes = format!(
        "{WORKER_NOTE}\n\n{}",
        DECLARED_NOTE.replace("{name}", &agent.name)
    );
    if !agent.instructions.is_empty() {
        notes = format!("{notes}\n\n{}", agent.instructions);
    }
    let mut profile = serde_json::to_value(agent).unwrap_or(Value::Null);
    profile["modelFromCall"] = json!(spawn.model.is_some());
    Ok(Launch {
        engine: agent.runs_on.engine.clone(),
        choice,
        inherited,
        notes,
        profile: Some(profile),
    })
}

/// The coordinator's model and effort for a worker on `engine` that names none, and
/// whether anything was taken from it.
fn inherit(task: &Task, engine: &str, source: &dyn WorkerSource) -> (ModelChoice, bool) {
    let choice = task.inherited_model(engine, &source.home_engine());
    let inherited = choice != ModelChoice::default();
    (choice, inherited)
}

/// A commit the model names: git resolves it in the repository (`--end-of-options`),
/// and nothing that could read as an option or carry a second argument reaches it.
fn checked_base(base: &str) -> Result<String, String> {
    let base = base.trim();
    let fine = !base.is_empty()
        && base.len() <= 200
        && !base.starts_with('-')
        && !base.chars().any(|c| c.is_whitespace() || c.is_control());
    match fine {
        true => Ok(base.to_owned()),
        false => Err(format!(
            "spawn_task: `{base}` is not a commit of the repository"
        )),
    }
}

/// The folder the coordinator's session was opened on, inside its repository; the
/// repository itself when that folder is gone.
fn session_folder(task: &Task) -> PathBuf {
    let folder = task.worktree.repo.join(&task.rules.dir);
    match folder.is_dir() {
        true => folder,
        false => task.worktree.repo.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_base_is_a_word_git_resolves_never_an_option() {
        assert_eq!(checked_base(" main ").unwrap(), "main");
        assert_eq!(checked_base("a1b2c3d").unwrap(), "a1b2c3d");
        for bad in ["", "--output=/tmp/x", "-n", "main extra", "a\nb"] {
            assert!(checked_base(bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            crate::engine::escape_beside_sandbox(DECLARED_NOTE),
            Vec::<String>::new()
        );
    }
}
