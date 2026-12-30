//! `delegate`: sub-agents of a task. Each one is a new engine with its own
//! read-only kernel on the task's worktree, so it can audit or review what the
//! task did and change nothing: no card, no checkpoint, no task of its own. It reads the web
//! where its task may without a card.
//! Everything it does is journaled under the task, as `agent.*`.
//!
//! A sub-agent is a declared agent by its name (`agent`, [`super::declared_agents`]), which
//! brings its engine, model, instructions and skills, or a bare `engine`.
use super::budget::AgentUsage;
use super::cell::engine_output;
use super::declared_agents::DeclaredAgents;
use super::host::{load_skill, result_taint};
use super::runtime::Auxiliary;
use super::search::grep;
use super::{Harness, HarnessError, Skills, Task};
use crate::engine::{
    cut, Engine, EngineError, EngineStep, ModelChoice, ModelInfo, ToolResult, AGENT_NOTE,
    AGENT_WEB_NOTE, DELEGATE_TOOL, MAX_AGENTS, REPORTS_LIMIT,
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

    /// [`Self::connect`] for a sub-agent that may also search with its provider's own tool, where
    /// its engine has one: a search then takes the time of a request, not of a whole session.
    fn connect_searching(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.connect(engine, worktree, notes, rules)
    }

    /// The registry id of the task's own engine: a declared agent without one runs on it.
    fn home_engine(&self) -> &str;

    /// How a sub-agent on `engine` would be paid, when it can be said before it is connected:
    /// the rules of an organization then refuse it before its program starts.
    fn connection(&self, engine: &str) -> Option<crate::org_policy::Connection> {
        let _ = engine;
        None
    }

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
    /// The task's mode, and what contaminated it before this call: they decide its
    /// sub-agents' web calls ([`Run::web`]) as they do its own.
    mode: crate::permissions::PermissionMode,
    contaminated: Vec<TaintSource>,
    /// What tells a contamination from a secret file of the task's own ([`Task::contaminated_by`]).
    judge: super::task::Judge<'a>,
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
                    self.org_agent(&engine, source.connection(&engine))
                        .map_err(|refusal| format!("delegate: {refusal}"))?;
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
            mode: task.mode,
            contaminated: task.taint.sources().to_vec(),
            judge: task.judge(),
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
        let mut sections = Vec::with_capacity(specs.len());
        let mut failed = 0;
        for (spec, report) in specs.iter().zip(reports) {
            let report = report?;
            failed += usize::from(!report.ok);
            let state = if report.ok { "report" } else { "FAILED" };
            let heading = format!("=== {} · {} ({state}) ===", spec.label(), spec.title);
            sections.push(json!([heading, report.text]));
        }
        let status = if failed == specs.len() { "error" } else { "ok" };
        let mut sections = Value::Array(sections);
        let redacted = crate::taint::value_tells(&sections, run.harness.config.baseline);
        // Masked whole, then cut: a value split by the cut would not be recognized.
        let cleaned = values.sanitize_value(&mut sections);
        let output = json!({
            "status": status,
            "stdout": joined_reports(&sections),
            "reports": true,
            "durationMs": started.elapsed().as_millis() as u64,
        });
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

/// The reports of a call under their headings (`[heading, report]` each), within
/// [`REPORTS_LIMIT`]: a short one leaves its room to the longer ones, and each of those is cut
/// in its own middle, so that none is lost to the others.
fn joined_reports(sections: &Value) -> String {
    let sections: Vec<(&str, &str)> = (sections.as_array().into_iter().flatten())
        .map(|section| {
            let part = |at: usize| section[at].as_str().unwrap_or_default();
            (part(0), part(1).trim_end())
        })
        .collect();
    // A heading, its line end and the blank line after the report.
    let around: usize = sections.iter().map(|(heading, _)| heading.len() + 3).sum();
    let mut room = REPORTS_LIMIT.saturating_sub(around);
    let mut order: Vec<usize> = (0..sections.len()).collect();
    order.sort_by_key(|&at| sections[at].1.len());
    let mut shares = vec![0; sections.len()];
    for (done, at) in order.into_iter().enumerate() {
        shares[at] = sections[at].1.len().min(room / (sections.len() - done));
        room -= shares[at];
    }
    let texts = sections.iter().zip(shares);
    texts
        .map(|((heading, report), share)| format!("{heading}\n{}", cut(report, share)))
        .collect::<Vec<_>>()
        .join("\n\n")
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

/// What every sub-agent of `task` is told first.
fn agent_note(task: &Task) -> String {
    match reads_web(&task.kernel.config) {
        true => format!("{AGENT_NOTE}\n\n{}", AGENT_WEB_NOTE),
        false => AGENT_NOTE.to_owned(),
    }
}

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
            notes: agent_note(task),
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
        "{}\n\n{}",
        agent_note(task),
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

    /// [`Self::tainted`], in the context of the one sub-agent `met` is of too.
    fn meets(&self, met: &Met, source: TaintSource) {
        if self.judge.contaminated_by(&source) {
            let mut held = met.lock().unwrap_or_else(|p| p.into_inner());
            if !held.contains(&source) {
                held.push(source.clone());
            }
        }
        self.tainted(source);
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
        self.used(&id, &launch.engine, usage);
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
        sub_agent_kernel(self.kernel, self.scratch, id, self.web_access())
    }

    fn web_access(&self) -> bool {
        reads_web(self.kernel)
    }

    /// What decides a web request of a sub-agent, who decided, and what contaminates it: the
    /// secrets its own words hold count first.
    fn decide_web(
        &self,
        method: &str,
        params: &Value,
        met: &Met,
        read: &[String],
    ) -> (crate::permissions::Decision, &'static str, Vec<TaintSource>) {
        let baseline = self.harness.config.baseline;
        if crate::taint::value_tells(params, baseline) {
            self.meets(met, TaintSource::redacted("agent.host_call", Some(method)));
        }
        for hit in self.values.find_in_value(params) {
            self.meets(
                met,
                TaintSource::masked("agent.host_call", Some(method), &hit),
            );
        }
        let mut taint = self.contaminated.clone();
        taint.extend(
            read.iter()
                .map(|path| TaintSource::File { path: path.clone() }),
        );
        taint.extend(
            met.lock()
                .unwrap_or_else(|p| p.into_inner())
                .iter()
                .cloned(),
        );
        let request = crate::permissions::PermissionRequest {
            kind: crate::permissions::RequestKind::HostCall,
            name: method.to_owned(),
            input: params.clone(),
        };
        let (decision, by) = self.harness.decide_unasked(
            self.task_id,
            self.turn,
            self.mode,
            &taint,
            &request,
            super::web::GRANT_KEY,
        );
        (decision, by, taint)
    }

    /// Whether a sub-agent starting now may search without a card: its engine then keeps its
    /// provider's own search.
    fn may_search(&self, met: &Met) -> bool {
        let probe = json!({ "query": "" });
        self.web_access()
            && matches!(
                self.decide_web(super::web::SEARCH, &probe, met, &[]).0,
                crate::permissions::Decision::Allow
            )
    }

    /// The engine of a sub-agent, ready for its prompt. `search`: with its provider's own search,
    /// if it has one ([`Engine::searches_natively`]).
    fn open(
        &self,
        launch: &Launch,
        search: bool,
        stop: &crate::engine::StopProbe,
    ) -> Result<Box<dyn Engine>, Failure> {
        let (name, notes) = (&launch.engine, &launch.notes);
        let (worktree, context) = (&self.kernel.worktree, launch.context.as_deref());
        let mut engine = match search {
            true => self
                .source
                .connect_searching(name, worktree, notes, context),
            false => self.source.connect(name, worktree, notes, context),
        }
        .map_err(Failure::Engine)?;
        // What it says of itself, now that it can: no prompt was sent.
        (self.harness.org_engine(engine.as_ref()))
            .map_err(|refusal| Failure::Engine(refusal.to_string()))?;
        engine.set_model(&launch.choice)?;
        if engine.uses_native_tools() {
            engine.set_mode(crate::permissions::PermissionMode::Plan)?;
        }
        engine.watch_stop(stop.clone());
        Ok(engine)
    }

    /// Counts what an engine of `id` used, once: a sub-agent may go through two. Empty: no
    /// prompt was sent since the last count.
    fn used(&self, id: &str, engine: &str, usage: Option<Vec<TokenUsage>>) {
        if usage.as_ref().is_some_and(Vec::is_empty) {
            return;
        }
        self.usage.lock().unwrap_or_else(|p| p.into_inner()).push((
            id.to_owned(),
            engine.to_owned(),
            usage,
        ));
    }

    /// A search the engine of `id` made itself, told once it is made, and journaled. No secret the
    /// harness knows of reached that engine ([`Self::drive`]): one in the query was in its prompt,
    /// or is a format it wrote, and ends the sub-agent. Returns why it stops.
    fn searched(
        &self,
        id: &str,
        payload: &Value,
        met: &Met,
    ) -> Result<Option<String>, HarnessError> {
        let (decision, _, taint) = self.decide_web(super::web::SEARCH, payload, met, &[]);
        let query = payload["query"].as_str().unwrap_or_default();
        let mut journaled = json!({
            "toolId": self.tool_id, "agentId": id, "query": self.values.sanitize(query).text,
        });
        if !taint.is_empty() {
            journaled["taint"] = json!(crate::taint::card_label(&taint));
        }
        self.record("agent.web_search", journaled)?;
        Ok(match decision {
            crate::permissions::Decision::Allow => None,
            crate::permissions::Decision::Deny { reason } => Some(format!(
                "[Stopped after a web search: {}]",
                self.values.sanitize(&reason).text
            )),
        })
    }

    /// A web call of the sub-agent `id`, whose engine is `engine`: decided by the task's mode,
    /// rules, grants and contamination, that of its sub-agents included, and refused where the
    /// task's own call would raise a card. It is journaled before it leaves, then with its result.
    fn web(
        &self,
        id: &str,
        engine: &dyn Engine,
        call: (&str, &Value),
        (met, read): (&Met, &[String]),
        (stopped, probe): (&dyn Fn() -> bool, crate::engine::StopProbe),
    ) -> Result<Result<Value, String>, HarnessError> {
        let (method, params) = call;
        let baseline = self.harness.config.baseline;
        let (decision, by, taint) = self.decide_web(method, params, met, read);
        let mut seen = params.clone();
        self.values.sanitize_value(&mut seen);
        let mut journaled = json!({
            "toolId": self.tool_id, "agentId": id, "method": method,
            "params": super::authorize::journal_preview(&seen), "by": by, "decision": decision,
        });
        if !taint.is_empty() {
            journaled["taint"] = json!(crate::taint::card_label(&taint));
        }
        self.record("agent.host_call", journaled)?;
        if let crate::permissions::Decision::Deny { reason } = decision {
            return Ok(Err(self.values.sanitize(&reason).text));
        }
        let mut search = AgentSearch {
            run: self,
            id,
            failure: None,
        };
        let result = super::web::sub_agent_web(
            self.harness,
            &mut search,
            engine,
            self.worktree,
            &self.control,
            call,
            (stopped, probe),
        );
        if let Some(error) = search.failure {
            return Err(error);
        }
        let held = match &result {
            Ok(reply) => reply.value.clone(),
            Err(error) => json!(error),
        };
        for source in result_taint(method, &held, self.values, baseline) {
            self.meets(met, source);
        }
        let result = super::web::deliver(result, self.values);
        let mut finished = json!({
            "toolId": self.tool_id, "agentId": id, "method": method, "ok": result.is_ok(),
        });
        match &result {
            Ok(reply) => finished["summary"] = json!(reply.journal),
            Err(error) => finished["error"] = json!(error),
        }
        self.record("agent.host_result", finished)?;
        Ok(result.map(|reply| reply.value))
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
        // Stopped already: no engine is started, no prompt sent.
        if let Some(reason) = self.stopped(personal) {
            return Err(stopped_report(Vec::new(), &reason));
        }
        let (met, mut done) = (Met::default(), Done::default());
        let stop_probe = self.stop_probe(personal);
        let mut engine = self.open(launch, self.may_search(&met), &stop_probe)?;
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
                    return Err(past_limit(said.pop()));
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
                        done.said(&text);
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
                    EngineStep::Event { kind, payload } if kind == "web.search_performed" => {
                        cells += 1;
                        done.searched(payload["query"].as_str().unwrap_or_default());
                        if let Some(stop) = self.searched(id, &payload, &met)? {
                            let said = said.pop().map(|text| format!("{text}\n\n"));
                            return Err(Failure::Engine(said.unwrap_or_default() + &stop));
                        }
                        // Made already, unlike a cell: it cannot be refused past the limit.
                        if cells > MAX_CELLS {
                            return Err(past_limit(said.pop()));
                        }
                    }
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
                            self.meets(&met, source);
                        }
                    }
                    EngineStep::Usage(report) if !report.is_empty() => *usage = Some(report),
                    EngineStep::Usage(_) => {}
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
                                let skills = &launch.skills;
                                let output = self.cell(
                                    id,
                                    skills,
                                    kernel,
                                    code,
                                    personal,
                                    engine.as_ref(),
                                    &met,
                                )?;
                                done.ran(code, &output);
                                // A search of its provider's cannot be held back: what this cell
                                // met never reaches that engine. Another takes over without it.
                                if engine.searches_natively() && !self.may_search(&met) {
                                    let receipt = engine.stop_with_usage("it met a secret");
                                    if !receipt.report.is_empty() {
                                        *usage = Some(receipt.report);
                                    }
                                    self.used(id, &launch.engine, usage.replace(Vec::new()));
                                    let why = crate::taint::card_label(
                                        &met.lock().unwrap_or_else(|p| p.into_inner()),
                                    );
                                    self.record(
                                        "agent.web_withdrawn",
                                        json!({ "toolId": self.tool_id, "agentId": id, "taint": why }),
                                    )?;
                                    if let Some(reason) = self.stopped(personal) {
                                        let said = std::mem::take(&mut said);
                                        return Err(stopped_report(said, &reason));
                                    }
                                    engine = self.open(launch, false, &stop_probe)?;
                                    // Stopped meanwhile: the resumed prompt is not sent.
                                    if let Some(reason) = self.stopped(personal) {
                                        let said = std::mem::take(&mut said);
                                        return Err(stopped_report(said, &reason));
                                    }
                                    engine
                                        .start_turn(&done.resume(&spec.prompt, &why))
                                        .map_err(|error| ended(engine.as_mut(), error))?;
                                    *usage = None;
                                    continue;
                                }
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

    #[allow(clippy::too_many_arguments)]
    fn cell(
        &self,
        id: &str,
        skills: &Skills,
        kernel: &mut KernelSupervisor,
        code: &str,
        personal: &Arc<AtomicBool>,
        engine: &dyn Engine,
        met: &Met,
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
            self.meets(met, TaintSource::File { path });
        }
        let failure = std::cell::RefCell::new(None);
        let web = |method: &str, params: &Value, read: &[String], cut: &dyn Fn() -> bool| {
            let stopped = || cut() || self.stopped(personal).is_some();
            self.web(
                id,
                engine,
                (method, params),
                (met, read),
                (&stopped, self.stop_probe(personal)),
            )
            .unwrap_or_else(|error| {
                failure.borrow_mut().get_or_insert(error);
                Err("the task stopped during this web call".into())
            })
        };
        let mut handler = AgentHandler {
            web: self.web_access().then_some(&web as &WebCall<'_>),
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
                let mut met = met.lock().unwrap_or_else(|p| p.into_inner());
                if !met.contains(&source) {
                    met.push(source.clone());
                }
                if !observed.contains(&source) {
                    observed.push(source);
                }
            }
        }
        if let Some(error) = failure.take() {
            return Err(Failure::Journal(error));
        }
        let (output, held) = engine_output(
            &outcome,
            &handler.output,
            state_lost,
            self.values,
            self.harness.config.baseline,
        );
        for source in held.sources("agent") {
            self.meets(met, source);
        }
        self.record(
            "agent.output",
            json!({ "toolId": self.tool_id, "agentId": id, "status": output["status"], "text": shown(&output) }),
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

/// What contaminated one sub-agent's own context since it started: it decides that sub-agent's
/// web access alone, as nothing of a sibling's context reaches it.
type Met = Mutex<Vec<TaintSource>>;

/// Longest account of its own work a sub-agent goes on from in a new session.
const RECAP_LIMIT: usize = 60_000;

/// What a sub-agent did so far, for the session that takes its task over.
#[derive(Default)]
struct Done(Vec<String>);

impl Done {
    fn said(&mut self, text: &str) {
        self.0.push(format!("You said:\n{text}"));
    }

    fn searched(&mut self, query: &str) {
        self.0.push(format!("You searched the web for: {query}"));
    }

    fn ran(&mut self, code: &str, output: &Value) {
        self.0.push(format!(
            "You ran:\n```python\n{code}\n```\nIt gave:\n```\n{}\n```",
            shown(output)
        ));
    }

    /// The prompt of the session that goes on with `prompt`; `why`: what the first one met.
    fn resume(&self, prompt: &str, why: &str) -> String {
        let (mut kept, mut length) = (Vec::new(), 0);
        for step in self.0.iter().rev() {
            length += step.len();
            if length > RECAP_LIMIT && !kept.is_empty() {
                kept.push("[Earlier steps are left out.]");
                break;
            }
            kept.push(step);
        }
        kept.reverse();
        format!(
            "{prompt}\n\n---\nYou began this task in another session, which had a web search of its own. You \
             go on here without any web access, since {why}. The kernel kept its variables. Do not repeat \
             what is done. So far:\n\n{}",
            kept.join("\n\n")
        )
    }
}

/// The end of a sub-agent that went on past its limit, with the last thing it `said`.
fn past_limit(said: Option<String>) -> Failure {
    let stop =
        format!("[Stopped: the sub-agent kept acting after its limit of {MAX_CELLS} cells.]");
    Failure::Limit(match said {
        Some(text) => format!("{text}\n\n{stop}"),
        None => stop,
    })
}

/// The text a cell's output shows.
fn shown(output: &Value) -> String {
    [&output["stdout"], &output["value"], &output["error"]]
        .into_iter()
        .filter_map(Value::as_str)
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What a sub-agent's web call is given: the method, its parameters, the secret files its cell
/// opened so far, and whether the cell was interrupted.
type WebCall<'a> = dyn Fn(&str, &Value, &[String], &dyn Fn() -> bool) -> Result<Value, String> + 'a;

/// A cell of a sub-agent: it reads, searches, loads skills and, as its task may without a card,
/// reads the web; every other host call is refused.
struct AgentHandler<'a> {
    /// `None`: the task has no web access.
    web: Option<&'a WebCall<'a>>,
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

    fn on_interruptible_host_call(
        &mut self,
        method: &str,
        params: &Value,
        interrupted: &dyn Fn() -> bool,
    ) -> Option<Result<Value, String>> {
        match self.web.filter(|_| super::is_web_method(method)) {
            // Cut by the interruption, it gets no reply, as in a cell of the task.
            Some(web) => {
                let reply = web(method, params, &self.read, interrupted);
                (!interrupted()).then_some(reply)
            }
            None => Some(self.on_host_call(method, params)),
        }
    }

    fn on_host_call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        match method {
            "env.info" => Ok(json!({ "subAgent": true, "readOnly": true })),
            "web.fetch" | "web.search" => {
                Err(format!("{method} is refused: this session has no web access"))
            }
            "search.grep" => {
                let search = self
                    .search
                    .ok_or("orcharness.grep is off: it needs the flag search.grep")?;
                let (value, _summary) = grep(search, params)?;
                let hits = value["matches"].as_array().into_iter().flatten();
                for path in hits.filter_map(|hit| hit["path"].as_str()) {
                    if crate::taint::is_secret_path(path) && !self.read.iter().any(|r| r == path) {
                        self.read.push(path.to_owned());
                    }
                }
                Ok(value)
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

/// A search of the sub-agent `id`: counted with what it uses, at the end of its call.
struct AgentSearch<'a> {
    run: &'a Run<'a>,
    id: &'a str,
    failure: Option<HarnessError>,
}

impl Auxiliary for AgentSearch<'_> {
    fn note(&mut self, kind: &str, mut payload: Value) -> bool {
        payload["agentId"] = json!(self.id);
        match self.run.record(kind, payload) {
            Ok(()) => true,
            Err(error) => {
                self.failure.get_or_insert(error);
                false
            }
        }
    }

    fn count(&mut self, engine: &str, usage: Option<Vec<TokenUsage>>) -> Result<(), HarnessError> {
        let mut used = self.run.usage.lock().unwrap_or_else(|p| p.into_inner());
        used.push((self.id.to_owned(), engine.to_owned(), usage));
        Ok(())
    }

    fn fail(&mut self, error: HarnessError) {
        self.failure.get_or_insert(error);
    }
}

/// Whether the sub-agents of a task on `kernel` have its web helpers.
fn reads_web(kernel: &KernelConfig) -> bool {
    kernel.helpers.iter().any(|helper| helper == "web")
}

/// A sub-agent's kernel from the task's: whatever the mode of the task, inside the
/// sandbox and read-only, in the bench's container too. `web`: it has the web helpers, the
/// only way out, answered by the harness ([`Run::web`]).
fn sub_agent_kernel(kernel: &KernelConfig, scratch: &Path, id: &str, web: bool) -> KernelConfig {
    let mut config = kernel.clone();
    config.task_id = id.to_owned();
    config.scratch_dir = scratch.join("agents").join(home_segment(id)).join("home");
    config.sandboxed = true;
    config.read_only = true;
    // In the bench's container too, as the reviewer's: confined there, or refused.
    config.confined_in_container = true;
    // Only the task's own cells keep a long output (`kernel-python.md`).
    config.retained_outputs = None;
    // No service call, no command of the host, no job: at most the web.
    config.helpers.clear();
    if web {
        config.helpers.push("web".into());
    }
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
        let config = sub_agent_kernel(&kernel, Path::new("/scratch"), "a1", false);
        assert!(config.sandboxed && config.read_only && config.confined_in_container);
        assert!(config.helpers.is_empty());
        // Of the task's helpers, the web at most.
        let mut kernel = kernel;
        kernel.helpers = ["service", "host_command", "web", "say", "rlm_jobs"]
            .map(str::to_owned)
            .to_vec();
        assert!(reads_web(&kernel));
        let config = sub_agent_kernel(&kernel, Path::new("/scratch"), "a1", true);
        assert_eq!(config.helpers, ["web"]);
        assert!(config.sandboxed && config.read_only && config.network.is_none());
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
        let many = |count: usize| json!({ "agents": vec![agent.clone(); count] });
        assert_eq!(parse(&many(MAX_AGENTS)).unwrap().len(), 10);
        assert!(parse(&many(MAX_AGENTS + 1)).is_err());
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

    /// Ten reports of a web search weighed 68 KB: the parent read three of them and started the
    /// seven others again.
    #[test]
    fn ten_long_reports_all_reach_the_parent_each_cut_in_its_own_middle() {
        let long = |n: usize| format!("START-{n} {} END-{n}", "é".repeat(4_000));
        let mut sections: Vec<Value> = (0..9)
            .map(|n| json!([format!("=== claude · {n} (report) ==="), long(n)]))
            .collect();
        sections.push(json!(["=== codex · short (report) ===", "Nothing.\n"]));
        let text = joined_reports(&json!(sections));
        assert!(text.len() < REPORTS_LIMIT + 1024, "{}", text.len());
        let (ok, read) = render_result(&ToolResult::Completed {
            id: "t".into(),
            output: json!({ "status": "ok", "stdout": text, "reports": true, "durationMs": 4 }),
            images: Vec::new(),
        });
        assert!(ok && read.ends_with(&text), "nothing more is cut");
        for n in 0..9 {
            for part in [
                format!("claude · {n} (report)"),
                format!("START-{n}"),
                format!("END-{n}"),
            ] {
                assert!(read.contains(&part), "{part}");
            }
        }
        assert_eq!(read.matches("bytes omitted").count(), 9);
        assert!(read.ends_with("=== codex · short (report) ===\nNothing."));
        // Few or short, they are told whole.
        let two = json!([["=== a ===", long(1)], ["=== b ===", "Done."]]);
        assert_eq!(
            joined_reports(&two),
            format!("=== a ===\n{}\n\n=== b ===\nDone.", long(1))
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
