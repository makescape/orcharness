//! The harness: drives the engine, checks every effect against the policy,
//! executes code in the sandboxed kernel, checkpoints the worktree and
//! journals each step before publishing it.
//!
//! Turn: consigne → engine → tool request → policy / card → kernel run(code)
//! → HostCall checks → checkpoint → journal. A refusal goes back to the
//! engine and nothing runs.
//!
//! - [`config`]: configuration, status and errors
//! - [`sink`]: where committed events are published (UI, terminal)
//! - [`task`]: a task from its worktree and kernel to its closing
//! - [`delete`]: a task deleted by the user, from its data to its journal
//! - [`checkpoints`]: back to a checkpoint, or a new task forked from one
//! - [`rebase`]: a task's change replayed on the project's current commit (`changes.rebase`)
//! - [`publish`]: a task's change pushed as one commit on a new branch (flag `changes.publish`)
//! - [`turn`]: one turn, the engine loop and its checkpoint
//! - [`authorize`]: policy, cards and decisions, all journaled
//! - [`grants`]: answers that cover a request for the turn or the task
//! - [`budget`]: tokens and API-equivalent dollars a task may spend
//! - [`places`]: how many turns of an engine run at once, the others in line
//! - [`taint`]: what made a task tainted, so that what leaves the machine takes a card
//! - [`secrets`]: the values of the task's secret files, masked in what the model and the journal get
//! - [`secret_watch`]: a secret file a running cell writes, read before its output is published
//! - [`cell`]: `run_code` in the task kernel, and what the engine gets back
//! - [`agents`]: `delegate`, read-only sub-agents on the task's worktree
//! - [`declared_agents`]: agents declared once (`agents/*.md`), run by `delegate(agent=…)`
//! - [`workers`]: `spawn_task`, `wait`, `result`: workers that write, each a task of its own
//! - [`plan`]: `plan_tasks`: a graph of workers, journaled, started as their dependencies end
//! - [`host`]: host calls made by a running cell (`termorcharness.*` in Python)
//! - [`images`]: images a cell shows the model, kept by their sha256 and bounded
//! - [`search`]: `termorcharness.grep`, the worktree search (flags `search.*`)
//! - [`fs`]: reads, writes and listings beneath the worktree that never follow a link
//! - [`rules`]: the project rules (`AGENTS.md`), read by termorcharness for every engine
//! - [`trust`]: the user's trust in what a project declares, skills and MCP servers
//! - [`skills`]: skills (`SKILL.md`) of the user and of a trusted project, for every engine
//! - [`mcp_servers`]: MCP servers declared by the user and by a trusted project
//! - [`python`]: which Python runs a kernel, and termorcharness's own environment (DEV-ESC-83)
mod agents;
mod apply;
mod assembly_recovery;
pub use assembly_recovery::assembly_recovery_needed;
mod authorize;
mod budget;
mod catalog;
mod cell;
mod checkpoints;
mod config;
mod declared_agents;
mod delete;
mod engine_restart;
mod fs;
mod goal;
mod grants;
mod host;
mod images;
pub mod mail;
mod mcp_servers;
mod messages;
mod native_memory;
pub mod placement;
mod places;
#[cfg(feature = "orchestration")]
mod plan;
mod publish;
mod python;
mod rebase;
mod resume;
pub mod review_loop;
mod rlm;
mod rules;
mod runtime;
mod web;
pub(crate) use web::is_web_method;
pub use web::WebPage;
mod search;
mod secret_broker;
mod secret_watch;
mod secrets;
mod sink;
mod skills;
pub mod systems;
mod taint;
mod task;
mod trust;
mod turn;
pub mod usage_summary;
pub mod worker_projects;
mod workers;

pub use agents::{AgentDeadline, AgentSource};
pub use apply::{last_applied, pending_apply, Applied};
pub use budget::{
    cost, price, Budget, Cost, Crossing, Limit, PoolView, Price, Rates, Spend, Tier, PRICES_AS_OF,
    WARNING_RATIO,
};
pub use catalog::{CatalogAgent, CatalogSkill, FolderCatalog};
pub use checkpoints::{CheckpointRestored, Forked};
pub use config::{toolchain, HarnessConfig, HarnessError, HarnessStatus, LimitCheckpoint};
pub use declared_agents::{
    user_agents_path, AgentOrigin, AgentWarning, DeclaredAgent, DeclaredAgents, Resolved, Role,
    AGENTS_LIMIT,
};
pub use fs::{
    list_beneath, read_beneath, write_attachment, write_attachment_new, write_beneath, Entry,
    EntryKind,
};
pub use goal::{GoalAction, GoalLimits, GoalMessage, GoalSpec, GoalState, GoalStatus, GoalStep};
pub use mcp_servers::{
    McpProbe, McpServerView, McpSettings, McpTool, McpVariables, ProjectMcpServer,
    ProjectMcpServers,
};
pub use native_memory::{
    native_memory_source, project_key, NativeMemory, NativeMemorySource,
    State as NativeMemoryState, MEMORY_LIMIT, MEMORY_LINES,
};
pub use places::{EnginePlaces, QueuedTurn};
#[cfg(feature = "orchestration")]
pub use plan::{
    recap_line, replay as replay_plans, worker_node_state, AssemblyProposal, AssemblyRecovery,
    NodeState, NodeView, PlanAssembly, PlanNode, PlanView, PriorPlan,
};
pub use publish::{GhProgram, PublishRequest, PublishTools, Published, PullRequest, SecretScan};
pub use python::{KernelPython, PythonEnvOutcome, PythonSource};
pub use rebase::{moves_base, task_base, unresolved_rebase, Bases, Conflicted, Rebased};
pub use resume::{recap, restart_recap, unfinished_turn, Reopened};
pub use rules::{
    native_user_rules, read_user, user_rules_path, Audience, NativeUserRules, Origin, RuleFile,
    Rules, RulesError, RulesFor, Skipped, UserRules, RULES_LIMIT,
};
pub use runtime::{
    runtime_session_key, CompletionStatus, ReviewConfig, ReviewTrigger, Reviewer, RuntimeOptions,
    VerificationCheck,
};
pub use secret_broker::{
    reference as secret_identity_reference, Identities as SecretIdentities, SecretStore,
    FILE as SECRET_IDENTITIES_FILE,
};
pub use sink::{EventSink, NullSink};
pub use skills::{
    is_skill_path, user_skills_path, Skill, SkillOrigin, SkillWarning, Skills, SKILLS_LIMIT,
};
pub use task::{
    folder_history, written_by_a_task, AdmittedTurn, Identity, Task, TurnControl, Written,
};
pub use trust::{
    project_of, Declaration, DeclarationKind, Declarations, ProjectTrust, Settled,
    SkippedDeclaration, TrustRecord, TrustState,
};
pub use turn::TurnSummary;
pub use workers::{WorkerRecord, WorkerSource, WorkerStart, WorkerState};
#[cfg(feature = "orchestration")]
pub use workers::{WorkerStatus, WorkerStep};

use crate::permissions::Approver;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard};
use termorcharness_sandbox as sandbox;
use termorcharness_store::journal::{Event, Journal};
use termorcharness_store::transcript::{self, Transcripts};

pub struct Harness {
    config: HarnessConfig,
    /// Shared with a rebuild of the Python environment on its own thread.
    journal: Arc<Journal>,
    transcripts: Transcripts,
    approver: Arc<dyn Approver>,
    sink: Arc<dyn EventSink>,
    next_card: AtomicU64,
    grants: Mutex<grants::Grants>,
    places: places::Places,
    /// The secret values of each open task that has some ([`secrets`]).
    secrets: Mutex<HashMap<String, Arc<crate::secret_values::SecretValues>>>,
    /// Set once an altered Python environment is being made again: once per
    /// process, never in a loop ([`python`]).
    python_env_rebuild: AtomicBool,
    /// Serializes mailbox ids, deduplication and read acknowledgements.
    mail: Mutex<()>,
    mail_notify: Mutex<Option<mail::Notify>>,
}

impl Harness {
    pub fn plan_auto_advance_enabled(&self) -> bool {
        cfg!(feature = "orchestration") && self.config.flags.on(crate::flags::Flag::PlanAutoAdvance)
    }

    pub fn open(
        mut config: HarnessConfig,
        approver: Arc<dyn Approver>,
        sink: Arc<dyn EventSink>,
    ) -> Result<Self, HarnessError> {
        std::fs::create_dir_all(&config.data_dir)?;
        termorcharness_platform::restrict_dir(&config.data_dir)?;
        // Checked here whoever built the config: a too wide directory never reaches a kernel.
        config.toolchains = config
            .toolchains
            .iter()
            .map(|dir| config::toolchain(dir, &config.data_dir))
            .collect::<Result<_, _>>()
            .map_err(HarnessError::Toolchain)?;
        let journal = Arc::new(Journal::open(config.data_dir.join("journal.sqlite3"))?);
        let transcripts = Transcripts::new(config.data_dir.join(transcript::DIR));
        // Card ids stay unique across restarts of the app.
        let next_card = AtomicU64::new(journal.last_seq()?.unwrap_or(0) as u64);
        config.budget.check().map_err(HarnessError::InvalidBudget)?;
        let places = places::Places::new(config.max_agents.clone());
        Ok(Self {
            config,
            journal,
            transcripts,
            approver,
            sink,
            next_card,
            grants: Mutex::default(),
            places,
            secrets: Mutex::default(),
            python_env_rebuild: AtomicBool::new(false),
            mail: Mutex::default(),
            mail_notify: Mutex::default(),
        })
    }

    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// One JSONL file per task, projected from the journal as it is written.
    pub fn transcripts(&self) -> &Transcripts {
        &self.transcripts
    }

    pub fn status(&self) -> HarnessStatus {
        HarnessStatus {
            // Shown, not chosen: no digest of the managed environment per status.
            python: self
                .shown_python()
                .map(|python| python.display().to_string()),
            sandbox: sandbox::backend(),
            data_dir: self.config.data_dir.display().to_string(),
        }
    }

    /// A panic while the lock was held cannot leave a half-added grant: the
    /// list is still usable.
    fn grants(&self) -> MutexGuard<'_, grants::Grants> {
        self.grants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Write-before-publish: an event that failed to commit is never shown.
    /// The transcript follows the journal; its failures never fail the turn.
    /// A value of the task's secret files is masked in every event, whatever its kind.
    fn record(
        &self,
        task_id: &str,
        turn: Option<u32>,
        kind: &str,
        mut payload: Value,
    ) -> Result<Event, HarnessError> {
        let report = kind == "engine.message" && self.wake_enabled();
        let remark = kind == "review.remark";
        if remark && crate::taint::value_holds_secret(&payload) {
            payload["tainted"] = Value::Bool(true);
        }
        let mut provenance = Vec::new();
        if report && crate::taint::value_holds_secret(&payload) {
            provenance.push(crate::taint::TaintSource::redacted("worker", None));
        }
        // Images leave first, as the journal does it: the base64 of one may look like a
        // known token format, and redacting it would keep it from being seen as an image.
        termorcharness_store::redact::strip_images(&mut payload);
        // The redaction with the masking, in one pass over the payload as it is: the
        // journal redacts again what it writes, and finds nothing left.
        if let Some(values) = self.secret_values(task_id) {
            let hits = values.sanitize_value(&mut payload).hits;
            if report {
                provenance.extend(
                    hits.iter()
                        .map(|hit| crate::taint::TaintSource::masked("worker", None, hit)),
                );
            }
            if remark && !hits.is_empty() {
                payload["tainted"] = Value::Bool(true);
            }
            if kind == "mail.sent" && !hits.is_empty() {
                payload["tainted"] = Value::Bool(true);
                let sources = payload["sources"].as_array_mut().expect("mail sources");
                sources.extend(hits.iter().map(|hit| {
                    serde_json::to_value(crate::taint::TaintSource::masked("mail", None, hit))
                        .expect("taint source serializes")
                }));
            }
        }
        if !provenance.is_empty() {
            payload["mailSources"] =
                serde_json::to_value(provenance).expect("taint sources serialize");
        }
        let event = self.journal.append(task_id, turn, kind, payload)?;
        self.transcripts.append(&self.journal, &event);
        self.sink.publish(&event);
        Ok(event)
    }

    /// A fact the host learns about a task's engine before it starts, such as the program
    /// that runs it (DEV-ESC-82), journaled as `engine.<engine>.<what>` beside the
    /// engine's own events. Both names are ids: lowercase letters, digits, `-` and `_`.
    pub fn record_engine_fact(
        &self,
        task_id: &str,
        engine: &str,
        what: &str,
        payload: Value,
    ) -> Result<(), HarnessError> {
        let id = |name: &str| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c))
        };
        if !id(engine) || !id(what) {
            return Err(HarnessError::Engine(crate::engine::EngineError(format!(
                "événement de moteur invalide : engine.{engine}.{what}"
            ))));
        }
        self.record(task_id, None, &format!("engine.{engine}.{what}"), payload)
            .map(|_| ())
    }
}
