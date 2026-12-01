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
use sha2::{Digest, Sha256};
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
    #[serde(default)]
    pub project: Option<String>,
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
    /// A previous intent exists: only adopt its registered worker, never create one.
    pub recover_only: bool,
    /// The resolved executor approved when an automatic plan was declared.
    pub route: Option<&'a str>,
    /// The journal sequence of the intent for this automatic attempt.
    pub intent_seq: Option<i64>,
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
    /// The user interrupted the coordinator while it started: stopped at once
    /// (DEV-ESC-116), its task and worktree kept.
    pub stopped: bool,
    /// Workers of this coordinator found again on the way to a free id: created before
    /// a stop of the app, their `worker.spawned` journaled now (DEV-ESC-118).
    pub adopted: Vec<String>,
}

/// Where [`Harness::free_worker_id`] got to.
enum FreeId {
    /// The task of this very node existed already: found again, not started again.
    Recovered(Started),
    Free {
        id: String,
        adopted: Vec<String>,
    },
}

/// How many taken ids a start steps over before it gives up: each one is a task or a
/// worktree left by a stop of the app, never reused and never deleted.
const MAX_SKIPPED: usize = 2 * MAX_WORKERS;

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
        if started.stopped {
            return Err(Refusal::Model(format!(
                "spawn_task: the user interrupted this turn while the worker {} started; it was stopped at \
once and nothing more starts now. Say where things stand and end your turn",
                started.id
            )));
        }
        let base = &started.base;
        let short = &base[..base.len().min(12)];
        let mut text = format!(
            "Worker {} started on {} from commit {short}: {}. It works in the background; call \
`wait` to know when it is done, then `result` to read its report and diff.",
            started.id,
            started.engine,
            one_line(&spawn.title)
        );
        if !started.adopted.is_empty() {
            text += &format!(
                "\nFound again after a stop of the app, not started again: {}. Read each with `result`; \
the user resumes them.",
                started.adopted.join(", ")
            );
        }
        Ok((text, Vec::new()))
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
        self.pool_left(&task.id)
            .map_err(|error| Refusal::Model(error.to_string()))?;
        let title = one_line(&spawn.title);
        if title.is_empty() || spawn.prompt.trim().is_empty() {
            return refuse("spawn_task: `title` and `prompt` cannot be empty".into());
        }
        // Created before a stop of the app, its start never journaled: found again, never a
        // second one; its id is never taken again.
        let project_request = spawn.project.as_ref().map(|_| format!("{turn}:{tool_id}"));
        if let Some(request) = &project_request {
            for worker in self.workers_of(&task.id)? {
                let events = self
                    .journal
                    .task_events(&worker.task)
                    .map_err(HarnessError::from)?;
                if events.iter().any(|event| {
                    event.kind == "task.created"
                        && event.payload["worker"]["project"]["requestId"] == request.as_str()
                }) {
                    return Ok(Started {
                        id: worker.task,
                        engine: worker.engine,
                        base: crate::harness::rebase::task_base(&events).unwrap_or_default(),
                        recovered: true,
                        stopped: false,
                        adopted: Vec::new(),
                    });
                }
            }
        }
        let (id, adopted) = match self.free_worker_id(
            task,
            turn,
            tool_id,
            slot,
            project_request.as_deref(),
        )? {
            FreeId::Recovered(started) => return Ok(started),
            FreeId::Free { .. } if slot.is_some_and(|slot| slot.recover_only) => {
                return refuse("plan_tasks: the original worker is no longer registered; reconcile its attempt before proceeding".into());
            }
            FreeId::Free { id, adopted } => (id, adopted),
        };
        let workers = self.workers_of(&task.id)?;
        let delegation = task
            .system
            .as_ref()
            .map(|system| &system.manifest.delegation);
        let max_workers = delegation
            .and_then(|limit| limit.max_workers)
            .unwrap_or(MAX_WORKERS);
        let max_running = delegation
            .and_then(|limit| limit.max_running)
            .unwrap_or(MAX_RUNNING_WORKERS);
        if workers.len() >= max_workers {
            return refuse(format!(
                "spawn_task: {max_workers} workers already started from this session: read their results"
            ));
        }
        let working = workers
            .iter()
            .filter(|w| source.state(&w.task) == WorkerState::Working)
            .count();
        if working >= max_running {
            return refuse(format!(
                "spawn_task: {max_running} workers are working: `wait` for one to end first"
            ));
        }
        let launch = launch(task, source.as_ref(), spawn).map_err(Refusal::Model)?;
        let identity = worker_identity(source.as_ref(), &launch.engine)
            .map_err(|e| Refusal::Model(format!("spawn_task: {e}")))?;
        if let Some(expected) = slot.and_then(|slot| slot.route) {
            if !source.isolated_worker_engine(&launch.engine)
                || launch_digest(&launch, &identity) != expected
            {
                return refuse(
                    "spawn_task: the plan worker's approved engine, account or agent has changed"
                        .into(),
                );
            }
        }
        let target = spawn
            .project
            .as_deref()
            .map(|project| {
                self.resolve_worker_project(project)
                    .map_err(|error| Refusal::Model(error.to_string()))
            })
            .transpose()?;
        if target.is_some()
            && (!source.isolated_worker_engine(&launch.engine)
                || !crate::engine::engine_sandboxed(&self.config.flags))
        {
            return refuse(
                "spawn_task: cross-project workers require an isolated engine and kernel".into(),
            );
        }
        let worker_mode = target
            .as_ref()
            .map_or(task.mode, |project| task.mode.narrowest(project.mode));
        let base = match (&target, &spawn.base) {
            (Some(project), None) => termorcharness_git::project_head(&project.path)
                .map_err(|error| Refusal::Model(format!("spawn_task: {error}")))?,
            (Some(_), Some(_)) => {
                return refuse("spawn_task: omit base for a cross-project worker".into())
            }
            (None, Some(base)) => checked_base(base).map_err(Refusal::Model)?,
            // The coordinator's folder as it is now, its last changes included.
            (None, None) => task
                .worktree
                .freeze_now(
                    &format!("termorcharness {} · base d'un travailleur", task.id),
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
        let mut worker = json!({
            "coordinator": task.id, "title": title, "engine": launch.engine,
            "agent": launch.profile.as_ref().map(|p| &p["name"]),
        });
        if !identity.relays.is_empty() {
            worker["relays"] = json!(identity.relays);
        }
        if let Some(slot) = slot {
            worker["plan"] = json!(slot.plan);
            worker["node"] = json!(slot.node);
            if let Some(seq) = slot.intent_seq {
                worker["attempt"] = json!(1);
                worker["intentSeq"] = json!(seq);
            }
        }
        if let Some(combined) = &combined {
            worker["combine"] = combined.journal.clone();
        }
        if let Some(target) = &target {
            worker["project"] = json!({
                "id": target.id, "requestId": project_request, "directoryIdentity": target.directory_identity,
            });
        }
        // Its folder in the repository, as the coordinator's: the same rules apply.
        let folder = target
            .as_ref()
            .map_or_else(|| session_folder(task), |project| project.path.clone());
        let mut worker_task = self
            .create_in_worktree(
                &folder,
                &id,
                (&base, combined.as_ref().map(|c| c.commit.as_str())),
                super::super::task::Start {
                    worker: Some(worker),
                    system: task
                        .system
                        .as_ref()
                        .map(|system| {
                            self.open_bound_system(system.binding.clone())
                                .map(|mut bound| {
                                    bound.inherited_mode = Some(worker_mode);
                                    bound
                                })
                        })
                        .transpose()
                        .map_err(|error| Refusal::Model(error.to_string()))?,
                    ..super::super::task::Start::new(worker_mode, identity.identity)
                },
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
            "agent": launch.profile, "base": base, "mode": worker_mode, "prompt": spawn.prompt,
        });
        if launch.inherited {
            spawned["modelInherited"] = json!(true);
        }
        if let Some(slot) = slot {
            spawned["plan"] = json!(slot.plan);
            spawned["node"] = json!(slot.node);
            if let Some(seq) = slot.intent_seq {
                spawned["attempt"] = json!(1);
                spawned["intentSeq"] = json!(seq);
            }
        }
        if let Some(combined) = combined {
            spawned["combine"] = combined.journal;
        }
        self.record(&task.id, Some(turn), "worker.spawned", spawned)?;
        let start = WorkerStart {
            coordinator: task.id.clone(),
            engine: launch.engine.clone(),
            choice: launch.choice,
            notes: if self.mail_enabled() {
                launch.notes.replace("without asking questions", "using `ask_coordinator` for content questions when needed (permission cards belong to the user)")
            } else {
                launch.notes
            },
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
        // An interruption that came while it started: `stop_workers` read the journal
        // before its `worker.spawned`, so it is stopped here, as it would have been there.
        let stopped = task.turn_control.interrupted();
        if stopped {
            source.stop(&id);
            self.record(
                &task.id,
                Some(turn),
                "worker.stopped",
                json!({ "task": id, "title": title, "reason": "interrupted" }),
            )?;
        }
        Ok(Started {
            id,
            engine: launch.engine,
            base,
            recovered: false,
            stopped,
            adopted,
        })
    }

    /// The next id free for a worker of `task`. On the way, a task of this coordinator
    /// created before a stop of the app that left its `worker.spawned` out is journaled
    /// now and not started again (the user resumes it): the one of `slot` itself ends the
    /// search. A task of someone else, or a worktree without a journal (a creation cut
    /// before `task.created`), is stepped over and left as it is.
    fn free_worker_id(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        slot: Option<PlanSlot>,
        project_request: Option<&str>,
    ) -> Result<FreeId, Refusal> {
        let mut adopted = Vec::new();
        let spawned = self.workers_of(&task.id)?;
        let first = spawned.len() + 1;
        for next in first..=first + MAX_SKIPPED {
            let id = format!("{}-w{next}", task.id);
            // Taken by a worker journaled already: after a step over, numbers and count part.
            if spawned.iter().any(|w| w.task == id) {
                continue;
            }
            let events = self.journal.task_events(&id).map_err(HarnessError::from)?;
            let Some(created) = events.iter().find(|e| e.kind == "task.created") else {
                if self.config.data_dir.join("worktrees").join(&id).exists() {
                    continue;
                }
                return Ok(FreeId::Free { id, adopted });
            };
            let worker = &created.payload["worker"];
            if worker["coordinator"] != task.id.as_str() {
                continue;
            }
            let ours = slot.is_some_and(|s| {
                worker["plan"] == s.plan
                    && worker["node"] == s.node
                    && s.intent_seq.is_none_or(|seq| {
                        created.seq > seq
                            && worker["attempt"] == 1
                            && worker["intentSeq"].as_i64() == Some(seq)
                    })
            }) || project_request
                .is_some_and(|request| worker["project"]["requestId"] == request);
            if !ours && slot.is_some_and(|slot| slot.intent_seq.is_some()) {
                continue;
            }
            let started = self.adopt_worker(task, turn, tool_id, &id, &events)?;
            if ours {
                return Ok(FreeId::Recovered(started));
            }
            adopted.push(id);
        }
        Err(Refusal::Model(format!(
            "spawn_task: no free worker id: {MAX_SKIPPED} ids of this session are taken by tasks \
left by earlier stops of the app"
        )))
    }

    /// Journals `worker.spawned` for the task `id`, created before a stop that left it
    /// out, with the plan and node its creation journaled, if any.
    pub(in crate::harness) fn adopt_worker(
        &self,
        task: &Task,
        turn: u32,
        tool_id: &str,
        id: &str,
        events: &[termorcharness_store::journal::Event],
    ) -> Result<Started, Refusal> {
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .expect("looked for by the caller");
        let worker = &created.payload["worker"];
        // `task.created.base`, unless a rebase moved it since.
        let base = crate::harness::rebase::task_base(events).unwrap_or_default();
        let engine = worker["engine"].as_str().unwrap_or_default().to_owned();
        let mut spawned = json!({
            "toolId": tool_id, "task": id, "title": worker["title"], "engine": engine,
            "base": base, "mode": created.payload["permissionMode"], "recovered": true,
        });
        for key in ["plan", "node", "combine", "attempt", "intentSeq"] {
            // What it combined, as its creation journaled it: never combined again.
            if !worker[key].is_null() {
                spawned[key] = worker[key].clone();
            }
        }
        self.record(&task.id, Some(turn), "worker.spawned", spawned)?;
        Ok(Started {
            id: id.to_owned(),
            engine,
            base,
            recovered: true,
            stopped: false,
            adopted: Vec::new(),
        })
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
    if task
        .system
        .as_ref()
        .is_some_and(|system| !system.allows_agent(spawn.agent.as_deref()))
    {
        return Err(format!(
            "spawn_task: agent `{}` is outside the system allowlist",
            spawn.agent.as_deref().unwrap_or("<unnamed>")
        ));
    }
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

pub(in crate::harness) fn route_digest(
    task: &Task,
    source: &dyn WorkerSource,
    spawn: &Spawn,
) -> Result<String, String> {
    let route = launch(task, source, spawn)?;
    if !source.isolated_worker_engine(&route.engine) {
        return Err("plan_tasks: automatic plans require isolated worker engines".into());
    }
    Ok(launch_digest(
        &route,
        &worker_identity(source, &route.engine)?,
    ))
}

/// Who a worker runs as, and where it may be relayed.
struct WorkerIdentity {
    identity: Identity,
    relays: Vec<String>,
}

impl std::ops::Deref for WorkerIdentity {
    type Target = Identity;
    fn deref(&self) -> &Identity {
        &self.identity
    }
}

fn worker_identity(source: &dyn WorkerSource, engine: &str) -> Result<WorkerIdentity, String> {
    Ok(WorkerIdentity {
        identity: Identity {
            account: source.account(engine)?,
            instance: source.instance(engine)?,
        },
        relays: source.relays(engine)?,
    })
}

fn launch_digest(launch: &Launch, identity: &WorkerIdentity) -> String {
    let mut payload = json!({
        "engine": launch.engine,
        "model": launch.choice.model,
        "effort": launch.choice.effort,
        "fast": launch.choice.fast,
        "agent": launch.profile,
        "account": identity.account,
        "instance": identity.instance,
    });
    // Only with relays: a route approved before them keeps its digest.
    if !identity.relays.is_empty() {
        payload["relays"] = json!(identity.relays);
    }
    format!("{:x}", Sha256::digest(payload.to_string().as_bytes()))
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
            crate::engine::termorcharness_beside_sandbox(DECLARED_NOTE),
            Vec::<String>::new()
        );
    }
}
