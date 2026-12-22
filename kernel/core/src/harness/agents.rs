//! `delegate`: sub-agents of a task. Each one is a new engine with its own
//! read-only kernel on the task's worktree, so it can audit or review what the
//! task did and change nothing: no card, no checkpoint, no task of its own.
//! Everything it does is journaled under the task, as `agent.*`.
//!
//! A sub-agent is a declared agent by its name (`agent`, [`super::declared_agents`]), which
//! brings its engine, model, instructions and skills, or a bare `engine`.
use super::budget::AgentUsage;
use super::cell::engine_output;
use super::declared_agents::DeclaredAgents;
use super::host::load_skill;
use super::search::grep;
use super::{Harness, HarnessError, Skills, Task};
use crate::engine::{
    Engine, EngineError, EngineStep, ModelChoice, ModelInfo, ToolResult, AGENT_NOTE, DELEGATE_TOOL,
    MAX_AGENTS,
};
use crate::secret_values::SecretValues;
use crate::taint::TaintSource;
use crate::usage::TokenUsage;
use orcharness_kernel_frames::Stream;
use orcharness_kernel_python::{ExecHandler, KernelConfig, KernelSupervisor};
use orcharness_kernel_search::WorktreeSearch;
use serde::Deserialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Cells of one sub-agent, as a bound on what a run away model can spend. No reason is
/// written for 60: it came with the extraction of this repository (commit 9e2372e,
/// 11/11/2026), unmeasured, a little under the main turn's 64
/// ([`super::HarnessConfig::max_tool_calls`]). Past it each call is refused with a request
/// for the report, so the sub-agent can still answer, unlike the main turn, which stops.
const MAX_CELLS: usize = 60;
/// Calls refused after [`MAX_CELLS`] before the sub-agent is stopped (DEV-ESC-117): a
/// model that keeps calling would otherwise hold `delegate` and spend without end.
const MAX_DENIED_AFTER_LIMIT: usize = 5;
/// Kept from a sub-agent's cell, for the model it answers to.
const OUTPUT_LIMIT: usize = 256 * 1024;

/// Connects the engines of sub-agents. The host owns accounts and binaries, the
/// harness only drives what it gets. Such an engine must not announce `delegate`.
pub trait AgentSource: Send + Sync {
    /// `engine` is an id of the driver's registry (`codex`, `claude`), refused there
    /// if unknown; `notes` go to its instructions, and `rules`, what orcharness adds of the
    /// project (its rules and its skills, [`Task::project_context`]), too: a sub-agent
    /// follows them like the agent that called it.
    fn connect(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String>;

    /// The registry id of the task's own engine: a declared agent without one runs on it.
    fn home_engine(&self) -> &str;

    /// The engines it can connect, by registry id; empty when it does not say, and a
    /// declared agent's engine is then not checked before `delegate`.
    fn engines(&self) -> Vec<String> {
        Vec::new()
    }

    /// Engines of the driver's registry left out of [`Self::engines`] because they act
    /// with their own tools, outside the isolated kernel, while the task's session is
    /// kernel-isolated: `delegate` refuses them by name before anything starts, and a
    /// declared agent on one is not loaded. Empty when none is.
    fn withheld(&self) -> Vec<String> {
        Vec::new()
    }

    /// The catalog of `engine` (`harness_models`), which a declared agent's model is
    /// resolved against; never an inference. Without it, the model stays unchecked.
    fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
        Err(format!("no catalog of {engine} here"))
    }
}

/// Shared wall-clock and task-stop bound for an auxiliary agent operation.
#[derive(Clone)]
pub struct AgentDeadline {
    pub(crate) at: Instant,
    pub(crate) turn: super::TurnControl,
}

impl AgentDeadline {
    /// Creates a deadline relative to now and attaches the supplied stop control.
    pub fn with_timeout(timeout: Duration, turn: super::TurnControl) -> Self {
        Self {
            at: Instant::now() + timeout,
            turn,
        }
    }

    /// Returns the remaining duration or the stop or timeout reason.
    pub fn remaining(&self) -> Result<Duration, String> {
        if let Some(reason) = self.turn.stopped() {
            return Err(reason);
        }
        if self.turn.interrupted() {
            return Err("auxiliary call interrupted".into());
        }
        self.at
            .checked_duration_since(Instant::now())
            .filter(|duration| !duration.is_zero())
            .ok_or_else(|| "auxiliary call deadline exceeded".into())
    }
}

/// One sub-agent of a call: a declared agent by its name, or a bare engine.
#[derive(Debug, Deserialize)]
struct AgentSpec {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    engine: Option<String>,
    title: String,
    prompt: String,
    #[serde(default)]
    model: Option<String>,
}

impl AgentSpec {
    /// Who answers in the reports: the agent's name, else its engine.
    fn label(&self) -> &str {
        self.agent
            .as_deref()
            .or(self.engine.as_deref())
            .unwrap_or_default()
    }
}

/// What one sub-agent runs on and with, once its spec is resolved.
struct Launch {
    engine: String,
    choice: ModelChoice,
    /// The choice is the session's own model or effort ([`Task::inherited_model`]),
    /// journaled as `modelInherited`.
    inherited: bool,
    notes: String,
    context: Option<String>,
    /// What `orcharness.skill` may load.
    skills: Skills,
    /// The declared agent's profile, for `agent.started`; `None` for a bare engine.
    profile: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Delegation {
    agents: Vec<AgentSpec>,
}

/// How a sub-agent ended, which the parent's model reads.
struct Report {
    ok: bool,
    text: String,
}

/// What each sub-agent shares with the others of its call.
struct Run<'a> {
    harness: &'a Harness,
    source: &'a dyn AgentSource,
    task_id: &'a str,
    turn: u32,
    tool_id: &'a str,
    kernel: &'a KernelConfig,
    /// The session's engine, whose user skills folders `kernel` reads.
    home: super::RulesFor,
    /// The user's skills folders `kernel` reads ([`Task::user_skill_roots`]).
    user_skill_roots: &'a [std::path::PathBuf],
    scratch: &'a Path,
    search: Option<&'a WorktreeSearch>,
    /// The parent's interruption (`agents_stop`), reset when a `delegate` call starts.
    stop: &'a AtomicBool,
    /// The same flag, for its engines' waits ([`Run::stop_probe`]).
    shared_stop: Arc<AtomicBool>,
    /// The parent turn's stop (`TurnControl::stop`): close, delete, a revoked system.
    control: super::TurnControl,
    /// The values of the task's secret files, masked in what the sub-agents' engines get.
    values: &'a SecretValues,
    /// What the sub-agents' cells held: their reports reach the task's model.
    taint: Mutex<Vec<TaintSource>>,
    /// The task's secret files, and its folder: what a sub-agent's kernel reads of them
    /// ([`ExecHandler::on_audit`]) taints the task, judged already (`observed`).
    view: super::secrets::SecretView,
    worktree: &'a Path,
    observed: Mutex<Vec<TaintSource>>,
    /// The last report of each sub-agent's engine, counted in the task's budget.
    usage: Mutex<Vec<AgentUsage>>,
}

impl Harness {
    /// Runs the sub-agents of one `delegate` call in parallel. An agent that
    /// fails is part of the result; only the journal failing stops the turn.
    /// Also returns what taints the task through their reports, and what each used.
    pub(super) fn delegate(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(Value, Vec<TaintSource>, Option<HarnessError>), HarnessError> {
        // What the task owns, settled as before a cell of its own: its sub-agents' reads of a
        // file the user changed since are the user's. The restart this may cost is said in
        // this very result, as a cell's would be.
        let restarted = self.prepare_secrets(task)?;
        let (mut result, sources, stopped) = self.delegate_settled(task, turn, tool_id, input)?;
        if let (Some(note), Some(fields)) = (restarted, result.as_object_mut()) {
            fields.insert("kernelRestarted".into(), json!(note));
        }
        Ok((result, sources, stopped))
    }

    #[allow(clippy::type_complexity)]
    fn delegate_settled(
        &self,
        task: &mut Task,
        turn: u32,
        tool_id: &str,
        input: &Value,
    ) -> Result<(Value, Vec<TaintSource>, Option<HarnessError>), HarnessError> {
        let source = task.agents.as_deref().expect("checked by the turn");
        let specs = parse(input, &task.declared_agents, source).and_then(|specs| {
            // A sub-agent whose own user rules file does not read gets its error.
            for spec in &specs {
                let engine = spec
                    .agent
                    .as_deref()
                    .and_then(|name| task.declared_agents.find(name))
                    .map(|agent| agent.runs_on.engine.clone())
                    .or_else(|| spec.engine.clone())
                    .unwrap_or_default();
                if !engine.is_empty() {
                    task.rules
                        .check(super::RulesFor::of(&engine))
                        .map_err(|error| format!("delegate: {error}"))?;
                }
            }
            // Confined read-only whatever the task's mode, they inherit its folder: checked
            // as a confined kernel's, before any of them starts.
            let git = task
                .worktree
                .common_dir()
                .map_err(|e| format!("delegate: {e}"))?;
            self.check_grants(&task.id, &task.worktree.path, &git, true)
                .map_err(|e| format!("delegate: {e}"))?;
            if let Some(system) = &task.system {
                for spec in &specs {
                    if !system.allows_agent(spec.agent.as_deref()) {
                        return Err(format!(
                            "delegate: agent `{}` is outside the system allowlist",
                            spec.agent.as_deref().unwrap_or("<unnamed>")
                        ));
                    }
                }
            }
            Ok(specs)
        });
        let specs = match specs {
            Ok(specs) => specs,
            Err(reason) => {
                // Answered in the journal too: the window shows why nothing started.
                self.record(
                    &task.id,
                    Some(turn),
                    "tool.result",
                    json!({ "toolId": tool_id, "status": "error", "output": reason }),
                )?;
                let refused = json!({ "status": "error", "error": reason });
                return Ok((refused, Vec::new(), None));
            }
        };
        let started = std::time::Instant::now();
        task.agents_stop.store(false, Ordering::SeqCst);
        let skills_of = |engine: &str| self.skills_for(task, engine);
        let launches: Vec<Launch> = specs
            .iter()
            .map(|spec| launch(task, spec, &skills_of))
            .collect::<Result<_, _>>()?;
        let values = task.secrets.values();
        let run = Run {
            harness: self,
            source,
            task_id: &task.id,
            turn,
            tool_id,
            kernel: &task.kernel.config,
            home: task.engine,
            user_skill_roots: &task.user_skill_roots,
            scratch: &task.scratch,
            search: task.search.as_ref(),
            stop: &task.agents_stop,
            shared_stop: Arc::clone(&task.agents_stop),
            control: task.turn_control.clone(),
            values: &values,
            taint: Mutex::default(),
            view: task.secret_view(),
            worktree: &task.worktree.path,
            observed: Mutex::default(),
            usage: Mutex::default(),
        };
        let reports: Vec<Result<Report, HarnessError>> = std::thread::scope(|scope| {
            let threads: Vec<_> = specs
                .iter()
                .zip(&launches)
                .enumerate()
                .map(|(index, (spec, launch))| {
                    let run = &run;
                    scope.spawn(move || run.agent(index + 1, spec, launch))
                })
                .collect();
            threads
                .into_iter()
                .map(|thread| {
                    thread.join().unwrap_or_else(|_| {
                        Ok(Report {
                            ok: false,
                            text: "the sub-agent stopped abruptly".into(),
                        })
                    })
                })
                .collect()
        });
        let mut text = String::new();
        let mut failed = 0;
        for (spec, report) in specs.iter().zip(reports) {
            let report = report?;
            failed += usize::from(!report.ok);
            let state = if report.ok { "report" } else { "FAILED" };
            text += &format!(
                "=== {} · {} ({state}) ===\n{}\n\n",
                spec.label(),
                spec.title,
                report.text
            );
        }
        let status = if failed == specs.len() { "error" } else { "ok" };
        let mut output = json!({
            "status": status,
            "stdout": text.trim_end(),
            "durationMs": started.elapsed().as_millis() as u64,
        });
        let redacted = crate::taint::value_tells(&output, run.harness.config.baseline);
        let cleaned = values.sanitize_value(&mut output);
        if redacted {
            run.tainted(TaintSource::redacted("agent", None));
        }
        for hit in cleaned.hits {
            run.tainted(TaintSource::masked("agent", None, &hit));
        }
        self.record(
            &task.id,
            Some(turn),
            "tool.result",
            json!({ "toolId": tool_id, "status": status, "output": output["stdout"] }),
        )?;
        let mut sources = run.taint.into_inner().unwrap_or_else(|p| p.into_inner());
        sources.retain(|source| task.contaminated_by(source));
        for source in run.observed.into_inner().unwrap_or_else(|p| p.into_inner()) {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
        let usage = run.usage.into_inner().unwrap_or_else(|p| p.into_inner());
        let stopped = self.count_agents(&task.id, &mut task.spend, turn, tool_id, &usage)?;
        Ok((output, sources, stopped))
    }
}

/// The sub-agents of a call, each a declared agent of `declared` or an engine: checked
/// before any starts, so the model fixes its call at once. An engine `source` withholds
/// from this session, or a declared agent on one, is refused with why.
fn parse(
    input: &Value,
    declared: &DeclaredAgents,
    source: &dyn AgentSource,
) -> Result<Vec<AgentSpec>, String> {
    let delegation: Delegation = serde_json::from_value(input.clone())
        .map_err(|e| format!("{DELEGATE_TOOL}: invalid input: {e}"))?;
    let count = delegation.agents.len();
    if count == 0 || count > MAX_AGENTS {
        return Err(format!(
            "{DELEGATE_TOOL}: between 1 and {MAX_AGENTS} agents, not {count}"
        ));
    }
    for spec in &delegation.agents {
        match (&spec.agent, &spec.engine) {
            (Some(_), Some(_)) => {
                return Err(format!(
                    "{DELEGATE_TOOL}: give a sub-agent either `agent` or `engine`, not both"
                ))
            }
            (None, None) => {
                return Err(format!(
                    "{DELEGATE_TOOL}: each sub-agent needs `agent` (a declared agent) or `engine`"
                ))
            }
            (None, Some(engine)) if source.withheld().contains(engine) => {
                return Err(format!(
                    "{DELEGATE_TOOL}: the engine `{engine}` acts with its own tools, outside the \
isolated kernel of this session, so no sub-agent of it runs there; the engines here are: {}",
                    source.engines().join(", ")
                ))
            }
            (Some(name), None) if declared.find(name).is_none() => {
                let known: Vec<&str> = declared.agents.iter().map(|a| a.name.as_str()).collect();
                if declared.withheld.contains(name) {
                    return Err(format!(
                        "{DELEGATE_TOOL}: the agent `{name}` runs on an engine that acts with its own \
tools, outside the isolated kernel of this session, so it does not run there; the declared \
agents here are: {}; the engines here are: {}",
                        if known.is_empty() { "none".to_owned() } else { known.join(", ") },
                        source.engines().join(", ")
                    ));
                }
                return Err(match known.is_empty() {
                    true => format!("{DELEGATE_TOOL}: no agent named `{name}`: none is declared"),
                    false => format!(
                        "{DELEGATE_TOOL}: no agent named `{name}`; the declared agents are: {}",
                        known.join(", ")
                    ),
                });
            }
            _ => {}
        }
    }
    Ok(delegation.agents)
}

/// Said to a declared agent before its own instructions.
const DECLARED_NOTE: &str =
    "The user declared you as the agent `{name}`. Your instructions follow; where \
they differ from the above, they win, except that your kernel stays read-only.";

/// What the sub-agent of `spec` runs on and with: a declared agent's engine, model,
/// instructions and skills, or a bare engine with the task's skills. A model the call
/// names replaces the declared one, on the same engine.
/// `skills_of`: the skills a sub-agent on an engine may load ([`Harness::skills_for`]),
/// before its declaration's own list.
fn launch(
    task: &Task,
    spec: &AgentSpec,
    skills_of: &dyn Fn(&str) -> Result<Skills, HarnessError>,
) -> Result<Launch, HarnessError> {
    let declared = spec
        .agent
        .as_deref()
        .and_then(|n| task.declared_agents.find(n));
    // The session's own engine: a sub-agent on it without a model of its own runs on
    // the session's model and effort.
    let home = task.agents.as_ref().map(|source| source.home_engine());
    let inherit = |engine: &str| {
        let choice = home.map_or_else(ModelChoice::default, |h| task.inherited_model(engine, h));
        let inherited = choice != ModelChoice::default();
        (choice, inherited)
    };
    let named = |model: &String| {
        let choice = ModelChoice {
            model: Some(model.clone()),
            ..ModelChoice::default()
        };
        (choice, false)
    };
    let Some(agent) = declared else {
        let engine = spec.engine.clone().unwrap_or_default();
        let (choice, inherited) = match &spec.model {
            Some(model) => named(model),
            None => inherit(&engine),
        };
        let skills = skills_of(&engine)?;
        return Ok(Launch {
            context: task.agent_context(&skills, &engine),
            engine,
            choice,
            inherited,
            notes: AGENT_NOTE.to_owned(),
            skills,
            profile: None,
        });
    };
    let skills = skills_of(&agent.runs_on.engine)?;
    let skills = match &agent.skills {
        Some(names) => skills.subset(names),
        None => skills,
    };
    let (choice, inherited) = match &spec.model {
        Some(model) => named(model),
        None if agent.runs_on.inherit => inherit(&agent.runs_on.engine),
        None => (
            ModelChoice {
                model_context: Default::default(),
                model: agent.runs_on.model.clone(),
                effort: agent.runs_on.effort.clone(),
                fast: None,
            },
            false,
        ),
    };
    let mut notes = format!(
        "{AGENT_NOTE}\n\n{}",
        DECLARED_NOTE.replace("{name}", &agent.name)
    );
    if !agent.instructions.is_empty() {
        notes = format!("{notes}\n\n{}", agent.instructions);
    }
    let mut profile = serde_json::to_value(agent).unwrap_or(Value::Null);
    profile["modelFromCall"] = json!(spec.model.is_some());
    // What it runs with here: a sub-agent reads, whatever its declaration allows a worker.
    profile["access"] = json!("read");
    Ok(Launch {
        engine: agent.runs_on.engine.clone(),
        choice,
        inherited,
        notes,
        context: task.agent_context(&skills, &agent.runs_on.engine),
        skills,
        profile: Some(profile),
    })
}

impl Run<'_> {
    /// Why its sub-agents must end now: the parent turn stopped (close, delete, a revoked
    /// system, a stopped plan), or the user interrupted it. One signal for the engine's
    /// waits, its steps, its cells and its teardown.
    fn stopped(&self, personal: &AtomicBool) -> Option<String> {
        self.control.stopped().or_else(|| {
            (self.stop.load(Ordering::SeqCst) || personal.load(Ordering::SeqCst))
                .then(|| "interrupted by the user".to_owned())
        })
    }

    fn stop_probe(&self, personal: &Arc<AtomicBool>) -> crate::engine::StopProbe {
        let personal = personal.clone();
        let (control, stop) = (self.control.clone(), self.shared_stop.clone());
        crate::engine::StopProbe::new(move || {
            control.stopped().or_else(|| {
                (stop.load(Ordering::SeqCst) || personal.load(Ordering::SeqCst))
                    .then(|| "interrupted by the user".to_owned())
            })
        })
    }

    fn tainted(&self, source: TaintSource) {
        let mut sources = self.taint.lock().unwrap_or_else(|p| p.into_inner());
        if !sources.contains(&source) {
            sources.push(source);
        }
    }

    fn record(&self, kind: &str, payload: Value) -> Result<(), HarnessError> {
        self.harness
            .record(self.task_id, Some(self.turn), kind, payload)
            .map(drop)
    }

    /// One sub-agent, from `agent.started`, with the profile it runs with (a declared
    /// agent's, resolved), to `agent.finished`.
    fn agent(
        &self,
        index: usize,
        spec: &AgentSpec,
        launch: &Launch,
    ) -> Result<Report, HarnessError> {
        let id = format!("{}-{index}", self.tool_id);
        let personal = self.control.agents.register(self.turn, &id, self.tool_id);
        let (engine, title) = (launch.engine.as_str(), spec.title.as_str());
        let mut started = json!({
            "toolId": self.tool_id, "agentId": id, "engine": engine, "title": title,
            "prompt": spec.prompt, "model": launch.choice.model,
        });
        if let Some(effort) = &launch.choice.effort {
            started["effort"] = json!(effort);
        }
        if launch.inherited {
            started["modelInherited"] = json!(true);
        }
        if let Some(profile) = &launch.profile {
            started["agent"] = profile.clone();
        }
        self.record("agent.started", started)?;
        let mut config = self.kernel_config(&id);
        self.harness.skills_kernel(
            &mut config,
            self.user_skill_roots,
            self.home,
            &launch.engine,
        );
        let mut kernel = KernelSupervisor::new(config);
        let mut usage = None;
        let outcome = self.drive(&id, spec, launch, &mut kernel, &mut usage, &personal.flag);
        // Stopped: its kernel is killed, not asked to finish what it runs.
        if self.stopped(&personal.flag).is_some() {
            kernel.terminate();
        } else {
            kernel.shutdown();
        }
        // Failed or not, what it used counts.
        self.usage.lock().unwrap_or_else(|p| p.into_inner()).push((
            id.clone(),
            launch.engine.clone(),
            usage,
        ));
        let mut limited = false;
        let report = match outcome {
            Ok(text) => Report { ok: true, text },
            Err(Failure::Engine(text)) => Report { ok: false, text },
            Err(Failure::Limit(text)) => {
                limited = true;
                Report { ok: false, text }
            }
            Err(Failure::Journal(error)) => return Err(error),
        };
        let mut finished = json!({ "toolId": self.tool_id, "agentId": id, "engine": engine, "title": title, "ok": report.ok, "text": report.text });
        if limited {
            finished["reason"] = json!("cell_limit");
        }
        // Its name only: the profile is in `agent.started`.
        if let Some(name) = launch.profile.as_ref().map(|p| &p["name"]) {
            finished["agent"] = json!({ "name": name });
        }
        self.record("agent.finished", finished)?;
        Ok(report)
    }

    fn kernel_config(&self, id: &str) -> KernelConfig {
        sub_agent_kernel(self.kernel, self.scratch, id)
    }

    /// A separate watermark per engine deduplicates intermediate and final reports.
    fn drive(
        &self,
        id: &str,
        spec: &AgentSpec,
        launch: &Launch,
        kernel: &mut KernelSupervisor,
        usage: &mut Option<Vec<TokenUsage>>,
        personal: &Arc<AtomicBool>,
    ) -> Result<String, Failure> {
        let context = launch.context.as_deref();
        // Stopped already: no engine is started, no prompt sent.
        if let Some(reason) = self.stopped(personal) {
            return Err(stopped_report(Vec::new(), &reason));
        }
        let mut engine = self
            .source
            .connect(
                &launch.engine,
                &self.kernel.worktree,
                &launch.notes,
                context,
            )
            .map_err(Failure::Engine)?;
        engine.set_model(&launch.choice)?;
        if engine.uses_native_tools() {
            engine.set_mode(crate::permissions::PermissionMode::Plan)?;
        }
        let stop_probe = self.stop_probe(personal);
        engine.watch_stop(stop_probe.clone());
        // Stopped while its engine connected: its prompt is not sent.
        if let Some(reason) = self.stopped(personal) {
            return Err(stopped_report(Vec::new(), &reason));
        }
        engine
            .start_turn(&spec.prompt)
            .map_err(|error| ended(engine.as_mut(), error))?;
        let outcome = (|| {
            let (mut said, mut cells, mut last) = (Vec::new(), 0, None);
            loop {
                if let Some(reason) = self.stopped(personal) {
                    return Err(stopped_report(std::mem::take(&mut said), &reason));
                }
                // Every action counts, whatever its kind: past the bound, the engine is let go
                // and the coordinator gets what was said.
                if cells > MAX_CELLS + MAX_DENIED_AFTER_LIMIT {
                    let stop = format!(
                    "[Stopped: the sub-agent kept acting after its limit of {MAX_CELLS} cells.]"
                );
                    return Err(Failure::Limit(match said.pop() {
                        Some(text) => format!("{text}\n\n{stop}"),
                        None => stop,
                    }));
                }
                let step = engine.next(last.take());
                if let Some(reason) = stop_probe.take_seen() {
                    return Err(stopped_report(std::mem::take(&mut said), &reason));
                }
                let step = step.map_err(|error| ended(engine.as_mut(), error))?;
                match step {
                    EngineStep::Done => break,
                    EngineStep::Say { text } => {
                        self.record(
                            "agent.message",
                            json!({ "toolId": self.tool_id, "agentId": id, "text": text }),
                        )?;
                        said.push(text);
                    }
                    EngineStep::Question { id, .. }
                    | EngineStep::Plan {
                        tool_id: Some(id), ..
                    } => {
                        last = Some(ToolResult::Denied {
                            id,
                            reason: "Interactive tools are unavailable in this run.".into(),
                        });
                    }
                    EngineStep::Plan { tool_id: None, .. } => {}
                    EngineStep::Delta { .. }
                    | EngineStep::Event { .. }
                    | EngineStep::ToolRefused { .. } => {}
                    // Its report reaches the task's model: what its tools saw taints the task.
                    EngineStep::NativeTool { payload, tool, .. } => {
                        cells += 1;
                        for source in
                            self.harness
                                .native_tool_sources(self.task_id, &payload, &tool)
                        {
                            self.tainted(source);
                        }
                    }
                    EngineStep::Usage(report) => *usage = Some(report),
                    EngineStep::NativePermission { id: call, .. }
                    | EngineStep::ToolPermission { id: call, .. } => {
                        cells += 1;
                        last = Some(ToolResult::Denied {
                        id: call,
                        reason:
                            "Sub-agents are read-only and cannot receive additional permissions."
                                .into(),
                    });
                    }
                    EngineStep::UseTool {
                        id: call,
                        name,
                        input,
                    } => {
                        cells += 1;
                        last = Some(match input.get("code").and_then(Value::as_str) {
                            _ if cells > MAX_CELLS => ToolResult::Denied {
                                id: call,
                                reason: format!(
                                    "limit of {MAX_CELLS} cells reached: write your report"
                                ),
                            },
                            Some(code) if name == "run_code" => {
                                let output =
                                    self.cell(id, &launch.skills, kernel, code, personal)?;
                                ToolResult::Completed {
                                    id: call,
                                    output,
                                    images: Vec::new(),
                                }
                            }
                            _ => ToolResult::Denied {
                                id: call,
                                reason: format!("{name} is not available to a sub-agent"),
                            },
                        });
                    }
                }
            }
            // The report is the last thing said: what comes before is its way there.
            said.pop()
                .ok_or_else(|| Failure::Engine("the sub-agent gave no answer".into()))
        })();
        outcome
    }

    fn cell(
        &self,
        id: &str,
        skills: &Skills,
        kernel: &mut KernelSupervisor,
        code: &str,
        personal: &AtomicBool,
    ) -> Result<Value, Failure> {
        let state_lost = kernel
            .ensure_started()
            .map_err(|e| Failure::Engine(e.to_string()))?
            .is_some_and(|start| start.state_lost);
        self.record(
            "agent.cell",
            json!({ "toolId": self.tool_id, "agentId": id, "code": code }),
        )?;
        for path in self.harness.cell_names(code) {
            self.tainted(TaintSource::File { path });
        }
        let mut handler = AgentHandler {
            search: self.search,
            skills,
            output: String::new(),
            stopped: &|| self.stopped(personal).is_some(),
            view: &self.view,
            worktree: self.worktree,
            read: Vec::new(),
        };
        let outcome = kernel
            .exec(code, &mut handler)
            .map_err(|e| Failure::Engine(e.to_string()))?;
        if !handler.read.is_empty() {
            let mut observed = self.observed.lock().unwrap_or_else(|p| p.into_inner());
            for path in std::mem::take(&mut handler.read) {
                let source = TaintSource::File { path };
                if !observed.contains(&source) {
                    observed.push(source);
                }
            }
        }
        let (output, held) = engine_output(
            &outcome,
            &handler.output,
            state_lost,
            self.values,
            self.harness.config.baseline,
        );
        for source in held.sources("agent") {
            self.tainted(source);
        }
        let shown = [&output["stdout"], &output["value"], &output["error"]]
            .into_iter()
            .filter_map(Value::as_str)
            .filter(|text| !text.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        self.record(
            "agent.output",
            json!({ "toolId": self.tool_id, "agentId": id, "status": output["status"], "text": shown }),
        )?;
        Ok(output)
    }
}

/// A sub-agent stopped before its report: its last complete message reaches the parent,
/// and the report says what is lost, the rest of its work.
fn stopped_report(mut said: Vec<String>, reason: &str) -> Failure {
    let note = format!(
        "[Stopped before its report ({reason}): its engine and its cell were stopped; \
         only its last complete message is kept, and any text it had not completed is lost.]"
    );
    Failure::Engine(match said.pop() {
        Some(text) => format!("{text}\n\n{note}"),
        None => note,
    })
}

/// A sub-agent whose engine process ended is not started again (DEV-ESC-100): its
/// coordinator reads why, and may delegate again.
fn ended(engine: &mut dyn Engine, error: EngineError) -> Failure {
    match engine.exited() {
        Some(exit) => Failure::Engine(format!(
            "The sub-agent's engine process ended before its report ({}): {}. A sub-agent \
             is not restarted; delegate again if you still need its report.",
            exit.status(),
            error.0
        )),
        None => error.into(),
    }
}

enum Failure {
    /// Ends the sub-agent, not the turn.
    Engine(String),
    /// Stopped past [`MAX_DENIED_AFTER_LIMIT`]: what it said, and why it stopped.
    Limit(String),
    /// The journal must hold everything: the turn stops.
    Journal(HarnessError),
}

impl From<EngineError> for Failure {
    fn from(error: EngineError) -> Self {
        Self::Engine(error.0)
    }
}

impl From<HarnessError> for Failure {
    fn from(error: HarnessError) -> Self {
        Self::Journal(error)
    }
}

/// A cell of a sub-agent: it reads, searches and loads skills, every other host call
/// is refused.
struct AgentHandler<'a> {
    search: Option<&'a WorktreeSearch>,
    skills: &'a Skills,
    output: String,
    /// The parent stopped or interrupted ([`Run::stopped`]): the cell is killed.
    stopped: &'a dyn Fn() -> bool,
    /// What the kernel read of the task's secret files ([`Run::observed`]): its report,
    /// the only way out of a sub-agent, comes after the cell.
    view: &'a super::secrets::SecretView,
    worktree: &'a Path,
    read: Vec<String>,
}

impl ExecHandler for AgentHandler<'_> {
    fn wake_in(&self) -> Option<Duration> {
        Some(crate::engine::STOP_POLL)
    }

    fn cancelled(&self) -> bool {
        (self.stopped)()
    }

    fn on_output(&mut self, _stream: Stream, text: &str) {
        if self.output.len() < OUTPUT_LIMIT {
            self.output.push_str(text);
        }
    }

    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "env.info" => Ok(json!({ "subAgent": true, "readOnly": true })),
            "search.grep" => {
                let search = self
                    .search
                    .ok_or("orcharness.grep is off: it needs the flag search.grep")?;
                grep(search, params).map(|(value, _summary)| value)
            }
            "skill.load" => load_skill(self.skills, params).map(|reply| reply.value),
            // Its report is text: the model that called it reads no image of its cells.
            "image.show" => Err("a sub-agent sends no image: report what matters in words".into()),
            // Refused in this step (issue #137): a call's card would ask the user, which a
            // sub-agent cannot do. OpenCode gives its sub-agents the tools its rules allow.
            "mcp.tools" | "mcp.call" | "mcp.resources" | "mcp.read" => Err(
                "MCP servers are not reachable from a sub-agent: say in your report what to ask them".into(),
            ),
            // Its parent's journal keeps reported problems: the parent reads the report.
            "problem.report" => Err(
                "a sub-agent reports no problem itself: say it in your report, the task that delegated can report it".into(),
            ),
            _ => Err(format!("{method} is refused: a sub-agent is read-only")),
        }
    }

    fn on_audit(&mut self, method: &str, params: &Value) {
        for path in self.view.audited(method, params, self.worktree) {
            if !self.read.contains(&path) {
                self.read.push(path);
            }
        }
    }
}

/// Longest kept part of an agent id in its directory name: room for the digest, far under any file name limit.
const HOME_SEGMENT_MAX: usize = 48;

/// The directory name of a sub-agent's home. Its id comes from the engine's tool call id, so it is outside data: kept
/// as is only when it is plain (`[A-Za-z0-9._-]`, no leading dot, short); otherwise its plain characters, then a digest
/// of the whole id so two ids never share a home. A quote, a slash or `..` never reaches the path, nor the sandbox
/// profile, which refuses such paths.
fn home_segment(id: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-".contains(c);
    if !id.is_empty()
        && !id.starts_with('.')
        && id.len() <= HOME_SEGMENT_MAX
        && id.chars().all(plain)
    {
        return id.to_owned();
    }
    let kept: String = id
        .chars()
        .map(|c| if plain(c) { c } else { '_' })
        .take(HOME_SEGMENT_MAX)
        .collect();
    let digest: String = Sha256::digest(id.as_bytes())[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{}-{digest}", kept.trim_start_matches('.'))
}

/// A sub-agent's kernel from the task's: whatever the mode of the task, inside the
/// sandbox and read-only, in the bench's container too.
fn sub_agent_kernel(kernel: &KernelConfig, scratch: &Path, id: &str) -> KernelConfig {
    let mut config = kernel.clone();
    config.task_id = id.to_owned();
    config.scratch_dir = scratch.join("agents").join(home_segment(id)).join("home");
    config.sandboxed = true;
    config.read_only = true;
    // In the bench's container too, as the reviewer's: confined there, or refused.
    config.confined_in_container = true;
    // Only the task's own cells keep a long output (`kernel-python.md`).
    config.retained_outputs = None;
    // A sub-agent sends nothing out: no service call.
    config.helpers.clear();
    config
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sub-agent's kernel is confined read-only whatever the task's mode, and takes
    /// the confined path in the bench's container as the reviewer's does, never the
    /// unconfined one.
    #[test]
    fn a_sub_agent_kernel_is_confined_even_in_the_container() {
        let kernel = KernelConfig {
            python: "/usr/bin/python3".into(),
            python_env: None,
            task_id: "t".into(),
            worktree: "/work".into(),
            runtime_dir: "/runtime".into(),
            scratch_dir: "/scratch/home".into(),
            denied_roots: Vec::new(),
            extra_directories: Vec::new(),
            readable_roots: Vec::new(),
            home: None,
            write_denied: Vec::new(),
            git_protected: false,
            windows_guard: false,
            linux_absent_guard: None,
            tool_dirs: Vec::new(),
            // A task in full access.
            sandboxed: false,
            read_only: false,
            confined_in_container: false,
            exec_timeout: std::time::Duration::from_secs(1),
            interrupt_grace: std::time::Duration::from_secs(1),
            startup_timeout: std::time::Duration::from_secs(1),
            limits: Default::default(),
            helpers: Vec::new(),
            retained_outputs: None,
            network: None,
            package_cache: None,
            login_path: true,
            git_identity: None,
            audit: None,
        };
        let config = sub_agent_kernel(&kernel, Path::new("/scratch"), "a1");
        assert!(config.sandboxed && config.read_only && config.confined_in_container);
    }

    #[test]
    fn a_sub_agent_home_is_named_by_plain_characters_only() {
        assert_eq!(home_segment("toolu_01ABC-2"), "toolu_01ABC-2");
        let quoted = home_segment("mcp-\"sdk-2\"-1");
        assert!(quoted.starts_with("mcp-_sdk-2_-1-"), "{quoted}");
        for id in [
            "mcp-\"sdk-2\"-1",
            "../../etc-0",
            "..",
            ".hidden",
            "a/b",
            "",
            &"x".repeat(300),
        ] {
            let segment = home_segment(id);
            assert!(
                !segment.is_empty() && !segment.starts_with('.'),
                "{id:?} -> {segment:?}"
            );
            assert!(
                segment
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)),
                "{id:?} -> {segment:?}"
            );
            assert!(
                segment.len() <= HOME_SEGMENT_MAX + 13,
                "{id:?} -> {segment:?}"
            );
        }
        // Two ids that differ only by an unsafe character never share a home.
        assert_ne!(home_segment("mcp-\"a\"-1"), home_segment("mcp-'a'-1"));
    }
    use crate::engine::render_result;

    /// A kernel-isolated session's source: `native` acts outside its kernel.
    struct Kernel;

    impl AgentSource for Kernel {
        fn connect(
            &self,
            engine: &str,
            _: &Path,
            _: &str,
            _: Option<&str>,
        ) -> Result<Box<dyn Engine>, String> {
            Err(format!("{engine} never starts in this test"))
        }

        fn home_engine(&self) -> &str {
            "codex"
        }

        fn engines(&self) -> Vec<String> {
            vec!["codex".into(), "claude".into()]
        }

        fn withheld(&self) -> Vec<String> {
            vec!["native".into()]
        }
    }

    #[test]
    fn a_delegation_is_checked_before_anything_starts() {
        let none = DeclaredAgents::default();
        let parse = |input: &Value| parse(input, &none, &Kernel);
        let agent = json!({ "engine": "codex", "title": "Review", "prompt": "Review it" });
        assert_eq!(parse(&json!({ "agents": [agent] })).unwrap().len(), 1);
        let chosen = json!({ "agents": [{ "engine": "claude", "title": "T", "prompt": "P", "model": "haiku" }] });
        assert_eq!(parse(&chosen).unwrap()[0].model.as_deref(), Some("haiku"));
        assert_eq!(parse(&json!({ "agents": [agent] })).unwrap()[0].model, None);
        assert!(parse(&json!({ "agents": [] })).is_err());
        assert!(parse(&json!({ "agents": [agent, agent, agent, agent, agent] })).is_err());
        assert!(parse(&json!({ "agents": [{ "engine": "codex" }] })).is_err());
        assert!(parse(&json!({})).is_err());
        let bare = json!({ "agents": [{ "title": "T", "prompt": "P" }] });
        assert!(parse(&bare).unwrap_err().contains("needs `agent`"));
        let both =
            json!({ "agents": [{ "agent": "a", "engine": "codex", "title": "T", "prompt": "P" }] });
        assert!(parse(&both).unwrap_err().contains("not both"));
        let named = json!({ "agents": [{ "agent": "reviewer", "title": "T", "prompt": "P" }] });
        assert!(parse(&named).unwrap_err().contains("none is declared"));
        // What the model reads of ours never names orcharness beside its sandbox (DEV-ESC-60).
        assert_eq!(
            crate::engine::orcharness_kernel_beside_sandbox(DECLARED_NOTE),
            Vec::<String>::new()
        );
    }

    /// A kernel-isolated session never starts a sub-agent on an engine acting outside
    /// its kernel, by `engine` or by a declared agent on it: refused with why, and with
    /// what it can run instead.
    #[test]
    fn an_engine_outside_the_kernel_is_refused_by_name() {
        let call = |spec: Value| json!({ "agents": [spec] });
        let none = DeclaredAgents::default();
        let refused = parse(
            &call(json!({ "engine": "native", "title": "T", "prompt": "P" })),
            &none,
            &Kernel,
        )
        .unwrap_err();
        assert!(
            refused.contains("`native` acts with its own tools")
                && refused.contains("isolated kernel")
                && refused.ends_with("the engines here are: codex, claude"),
            "{refused}"
        );
        assert_eq!(
            crate::engine::orcharness_kernel_beside_sandbox(&refused),
            Vec::<String>::new()
        );
        let codex = call(json!({ "engine": "codex", "title": "T", "prompt": "P" }));
        assert_eq!(parse(&codex, &none, &Kernel).unwrap().len(), 1);
        let mut withheld = DeclaredAgents::default();
        withheld.withheld.push("explorer".into());
        let named = call(json!({ "agent": "explorer", "title": "T", "prompt": "P" }));
        let refused = parse(&named, &withheld, &Kernel).unwrap_err();
        assert!(
            refused.contains("the agent `explorer` runs on an engine that acts with its own tools")
                && refused.contains("the declared agents here are: none")
                && refused.ends_with("the engines here are: codex, claude"),
            "{refused}"
        );
        let unknown = call(json!({ "agent": "other", "title": "T", "prompt": "P" }));
        assert!(parse(&unknown, &withheld, &Kernel)
            .unwrap_err()
            .contains("no agent named `other`"));
        assert_eq!(
            crate::engine::orcharness_kernel_beside_sandbox(&refused),
            Vec::<String>::new()
        );
    }

    #[test]
    fn the_parent_reads_the_reports_as_the_output_of_its_call() {
        let output = json!({ "status": "ok", "stdout": "=== codex · Review (report) ===\nNothing to report", "durationMs": 4 });
        let (ok, text) = render_result(&ToolResult::Completed {
            id: "t".into(),
            output,
            images: Vec::new(),
        });
        assert!(ok);
        assert!(text.starts_with("status: ok (4 ms)"));
        assert!(text.contains("=== codex · Review (report) ==="));
    }
}
