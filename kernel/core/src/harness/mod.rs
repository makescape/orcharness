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
//! - [`release`]: a closed task's worktree removed only as its user saw it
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
//! - [`host`]: host calls made by a running cell (`orcharness.*` in Python)
//! - `network`: the way off the machine of a kernel, and who decides of each connection
//! - [`images`]: images a cell shows the model, kept by their sha256 and bounded
//! - [`search`]: `orcharness.grep`, the worktree search (flags `search.*`)
//! - [`fs`]: reads, writes and listings beneath the worktree that never follow a link
//! - [`rules`]: the project rules (`AGENTS.md`), read by orcharness for every engine
//! - [`memory`]: notes the user approved, given to the next sessions (flag `memory.notes`)
//! - [`extensions`]: packages of skills, commands and MCP servers the user installs (flag `extensions`)
//! - [`trust`]: the user's trust in what a project declares, skills and MCP servers
//! - [`skills`]: skills (`SKILL.md`) of the user and of a trusted project, for every engine
//! - [`mcp_servers`]: MCP servers declared by the user and by a trusted project
//! - [`python`]: which Python runs a kernel, and orcharness's own environment (DEV-ESC-83)
mod agent_interrupt;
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
mod decision;
mod declared_agents;
mod delete;
mod engine_restart;
pub mod extensions;
mod fresh;
mod fs;
mod goal;
mod grants;
mod project_grants;
pub use project_grants::ProjectRule;
mod hooks;
mod host;
mod host_command;
mod images;
pub mod mail;
mod mcp_servers;
pub mod memory;
mod messages;
mod network;
pub(crate) use network::CONNECTION;
pub use network::{Allowed, Lease, ProxyGate, RunningProxy, StartProxy};
pub use task::offline;
#[cfg(feature = "orchestration")]
mod mission;
#[cfg(feature = "orchestration")]
pub use mission::{
    MissionAmounts, MissionAttempt, MissionBudgetPolicy, MissionCandidate, MissionCheck,
    MissionCheckDefinition, MissionCheckRequest, MissionCheckpoint, MissionContinuation,
    MissionCoordinatorTurn, MissionDecisionAnswer, MissionDecisionReceipt, MissionDecisionResult,
    MissionDecisionTopic, MissionDecisionTurn, MissionEvidenceBinding, MissionExecutor,
    MissionFinding, MissionFindingSeverity, MissionLimits, MissionOutcome, MissionQuestionContext,
    MissionReport, MissionReview, MissionReviewLimits, MissionReviewObjective, MissionReviewPoll,
    MissionReviewRequest, MissionReviewTarget, MissionReviewer, MissionStopProof, MissionVerdict,
    MissionVerification, MissionVerificationPolicy, MissionWorkerReport,
    OperatorDecision as MissionOperatorDecision,
};
mod org;
mod outputs;
pub mod placement;
#[cfg(feature = "policy-fixture")]
pub use org::FIXTURE as POLICY_FIXTURE;
mod places;
#[cfg(feature = "orchestration")]
mod plan;
mod plan_approval;
mod publish;
mod python;
mod rebase;
mod release;
mod resume;
mod retention;
pub use release::{CopyRelease, CopyState, Kept, Publication, ReleaseReceipt, WorktreeCopy};
pub use retention::WorktreeRelease;
mod rlm;
mod roots;
mod rules;
mod runtime;
mod web;
pub(crate) use web::is_web_method;
pub use web::{Borrowable, WebPage};
mod search;
mod secret_broker;
mod secret_watch;
mod secrets;
mod session_metadata;
mod session_title;
mod side_question;
pub use side_question::side_question_identity;
mod shown;
mod sink;
mod steering;
pub use steering::Steering;
pub use turn::{EditorAttachment, EditorMessage, UserShellResult};
mod skills;
pub mod systems;
mod taint;
mod task;
mod trust;
mod turn;
pub mod usage_summary;
mod workers;
mod write_diff;

pub use agents::{AgentDeadline, AgentSource};
pub use apply::{last_applied, pending_apply, Applied};
pub use budget::{
    cost, price, Budget, Cost, Crossing, Limit, Price, Rates, Spend, Tier, PRICES_AS_OF,
    WARNING_RATIO,
};
pub use catalog::{CatalogAgent, CatalogSkill, FolderCatalog};
pub use checkpoints::{
    CheckpointRestored, CopyKept, FileEffect, Forked, HistoryPreview, KeptCopy, NoCopy, RequestKey,
    RestorePreview, TurnChange, TurnEdit, TurnFiles, TurnFilesEffect, TurnHistory,
    TurnHistoryLookup, TurnHistoryOutcome, TurnHistoryReceipt, TurnHistoryRefusal,
    TurnHistoryRefused, TurnRef, VariantFiles, VariantFork, VariantLookup, VariantOutcome,
    VariantReceipt, VariantRefusal,
};
pub use config::{toolchain, HarnessConfig, HarnessError, HarnessStatus, LimitCheckpoint};
pub use decision::{left_question_prompt, DecisionState, DecisionSubject};
pub use declared_agents::{
    user_agents_path, AgentOrigin, AgentWarning, DeclaredAgent, DeclaredAgents, Resolved, Role,
    AGENTS_LIMIT,
};
pub use fresh::FreshContext;
pub use fs::{
    list_beneath, read_beneath, write_attachment, write_attachment_new, write_beneath, Entry,
    EntryKind,
};
pub use goal::{
    GoalAction, GoalKey, GoalLimits, GoalMessage, GoalRequest, GoalSpec, GoalState, GoalStatus,
    GoalStep,
};
pub use hooks::user_hooks_path;
pub use mcp_servers::{
    native_mcp_files, opencode_mcp_files, McpFileView, McpGateway, McpGatewayDecision,
    McpGatewayServer, McpGatewayStart, McpLoginView, McpProbe, McpPromptArgument, McpPromptView,
    McpServerStatus, McpServerView, McpSettings, McpTool, McpVariables, NativeMcp,
    ProjectMcpServer, ProjectMcpServers,
};
pub use places::{EnginePlaces, QueuedTurn};
#[cfg(feature = "orchestration")]
pub use plan::{
    recap_line, replay as replay_plans, worker_node_state, NodeState, NodeView, PlanNode, PlanView,
    RETIRED_PLAN,
};
pub use publish::{GhProgram, PublishRequest, PublishTools, Published, PullRequest, SecretScan};
pub use python::{KernelPython, PythonEnvOutcome, PythonSource};
pub use rebase::{moves_base, task_base, unresolved_rebase, Bases, Conflicted, Rebased};
pub use resume::{
    adopted_session, left_behind, native_resume_barred, native_session, recap, renewed_recap,
    restart_recap, switched_recap, unfinished_turn, Adopted, NativeSession, Reopened,
};
pub use roots::{
    primary_root, root_id, root_name, RootFile, RootName, RootObserved, RootOutcome, RootRefusal,
    RootRestored, RootState, RootView, PRIMARY_ROOT,
};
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
pub use session_metadata::SessionMetadata;
pub use sink::{EventSink, NullSink};
pub use skills::{
    is_skill_path, native_user_skills, user_skills_path, NativeUserSkills, Skill, SkillOrigin,
    SkillWarning, Skills, SKILLS_LIMIT,
};
pub use task::{
    folder_history, reader::WorktreeReader, written_by_a_task, AdmittedTurn, Identity, Task,
    TurnControl, Written,
};
pub use trust::{
    project_of, Declaration, DeclarationKind, Declarations, ProjectTrust, Settled,
    SkippedDeclaration, TrustRecord, TrustState,
};
pub use turn::TurnSummary;
#[cfg(feature = "orchestration")]
pub use workers::{worker_status, WorkerStatus, WorkerStep};
pub use workers::{WorkerRecord, WorkerSource, WorkerStart, WorkerState};

use crate::permissions::Approver;
use orcharness_kernel_sandbox as sandbox;
use orcharness_kernel_store::journal::{Event, Journal};
use orcharness_kernel_store::transcript::{self, Transcripts};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, MutexGuard};

/// Owns task configuration and shared state for journals, permissions and runtimes. The
/// state is counted: a thread that decides for a task outside its turn (the proxy of its
/// kernel, `network`) reaches it as long as the harness is open, and never keeps it open.
pub struct Harness(Arc<HarnessState>);

impl std::ops::Deref for Harness {
    type Target = HarnessState;

    fn deref(&self) -> &HarnessState {
        &self.0
    }
}

/// What a [`Harness`] is made of; nothing of it is reached from outside.
pub struct HarnessState {
    config: HarnessConfig,
    /// Shared with a rebuild of the Python environment on its own thread.
    journal: Arc<Journal>,
    transcripts: Transcripts,
    approver: Arc<dyn Approver>,
    sink: Arc<dyn EventSink>,
    next_card: AtomicU64,
    grants: Mutex<grants::Grants>,
    project_grants: Mutex<()>,
    places: places::Places,
    /// The secret values of each open task that has some ([`secrets`]).
    secrets: Mutex<HashMap<String, Arc<crate::secret_values::SecretValues>>>,
    /// The folder of each open task, which its cards name (`Card::project`).
    projects: Mutex<HashMap<String, String>>,
    /// The open tasks with rights by folder: their cards name one ([`roots`]).
    rooted: Mutex<std::collections::HashSet<String>>,
    /// The proxy of each task that has one: a new secret closes its tunnels ([`network`]).
    proxies: Mutex<HashMap<String, std::sync::Weak<network::TaskProxy>>>,
    /// The tasks a command of the user's runs in now, in the upcoming turn: their cards say
    /// « for the turn » reaches the end of the next agent turn (`turn/shell.rs`).
    shells: Mutex<std::collections::HashSet<String>>,
    /// Set once an altered Python environment is being made again: once per
    /// process, never in a loop ([`python`]).
    python_env_rebuild: AtomicBool,
    /// Serializes wake decisions and their ceiling (`mail.wake`).
    mail: Mutex<()>,
    session_metadata: Mutex<()>,
    session_titles: session_title::SessionTitles,
    budget_usage: Mutex<()>,
    /// The prompt cache of each task's conversations, for `cache.miss`.
    cache_watch: Mutex<usage_summary::cache::CacheWatch>,
    /// The MCP connections of open tasks and the logins under way ([`mcp_servers`]).
    mcp: mcp_servers::McpRuntime,
    memory: memory::Runtime,
    extensions: extensions::Runtime,
    /// The rules of this machine's organization, read once, and their audit log ([`org`]).
    org: org::Org,
}

impl Harness {
    /// Opens the private data directory and journal, and validates shared settings.
    pub fn open(
        mut config: HarnessConfig,
        approver: Arc<dyn Approver>,
        sink: Arc<dyn EventSink>,
    ) -> Result<Self, HarnessError> {
        std::fs::create_dir_all(&config.data_dir)?;
        orcharness_kernel_platform::restrict_dir(&config.data_dir)?;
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
        // Rules that cannot be used refuse every turn, never this opening: the threads stay
        // readable, and the client can say what is wrong.
        let org = org::Org::open(&config);
        let harness = Self(Arc::new(HarnessState {
            config,
            journal,
            transcripts,
            approver,
            sink,
            next_card,
            grants: Mutex::default(),
            project_grants: Mutex::default(),
            places,
            secrets: Mutex::default(),
            projects: Mutex::default(),
            rooted: Mutex::default(),
            proxies: Mutex::default(),
            shells: Mutex::default(),
            python_env_rebuild: AtomicBool::new(false),
            mail: Mutex::default(),
            session_metadata: Mutex::default(),
            session_titles: Default::default(),
            budget_usage: Mutex::default(),
            cache_watch: Mutex::default(),
            mcp: mcp_servers::McpRuntime::default(),
            memory: memory::Runtime::open(),
            extensions: extensions::Runtime::default(),
            org,
        }));
        #[cfg(unix)]
        harness.open_audit();
        Ok(harness)
    }

    /// Access to the journal used for this harness's tasks.
    pub fn journal(&self) -> &Journal {
        &self.journal
    }

    /// One JSONL file per task, projected from the journal as it is written.
    pub fn transcripts(&self) -> &Transcripts {
        &self.transcripts
    }

    /// Reports the detected interpreter, sandbox backend and data path.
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

    /// Announces the observed Claude cache prefix before the host changes the chosen model to
    /// `next_model`, which runs on `resolved`. Unknown, or the model that already ran: nothing
    /// is known to change, and nothing is said.
    pub fn note_claude_model_change(
        &self,
        task_id: &str,
        next_model: &str,
        resolved: Option<&str>,
    ) -> Result<(), HarnessError> {
        let Some(resolved) = resolved else {
            return Ok(());
        };
        let estimate = self
            .cache_watch
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .claude_model_change(task_id, resolved);
        if let Some((from, tokens)) = estimate {
            self.record(
                task_id,
                None,
                "cache.model_change",
                serde_json::json!({
                    "engine": "claude", "fromModel": from, "toModel": next_model,
                    "estimatedUncachedTokens": tokens,
                }),
            )?;
        }
        Ok(())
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
        // Images leave first, as the journal does it: the base64 of one may look like a
        // known token format, and redacting it would keep it from being seen as an image.
        orcharness_kernel_store::redact::strip_images(&mut payload);
        // A diagnostic of an engine's request holds the prompt, the user's notes before it.
        if kind.starts_with("engine.") {
            memory::hide(&mut payload);
        }
        // The redaction with the masking, in one pass over the payload as it is: the
        // journal redacts again what it writes, and finds nothing left.
        if let Some(values) = self.secret_values(task_id) {
            values.sanitize_value(&mut payload);
        }
        // Before the journal: an action the audit log could not take is not told as done.
        #[cfg(unix)]
        self.audit_event(task_id, turn, kind, &payload)?;
        let event = self.journal.append(task_id, turn, kind, payload)?;
        self.transcripts.append(&self.journal, &event);
        self.sink.publish(&event);
        // A request of an engine that missed the prompt cache, as it happens.
        if usage_summary::cache::CacheWatch::watches(kind) {
            let miss = self
                .cache_watch
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .observe(&event);
            if let Some(miss) = miss {
                self.record(task_id, turn, "cache.miss", miss.payload())?;
            }
        }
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
                "invalid engine event: engine.{engine}.{what}"
            ))));
        }
        self.record(task_id, None, &format!("engine.{engine}.{what}"), payload)
            .map(|_| ())
    }
}
