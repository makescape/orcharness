//! What the harness is opened with, what it reports, and how it fails.
use crate::engine::EngineError;
use crate::flags::Flags;
use crate::permissions::Policy;
use orcharness_kernel_git::GitError;
use orcharness_kernel_python::{Cap, KernelError};
use orcharness_kernel_store::journal::JournalError;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error(transparent)]
    Git(#[from] GitError),
    #[error(transparent)]
    Kernel(#[from] KernelError),
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error("task {0} already exists")]
    TaskExists(String),
    #[error("{0}")]
    Toolchain(String),
    /// Said in the thread as the turn's failure: what stopped, what became of the
    /// checkpoint, what to do.
    #[error("{}", step_limit_message(*.0, *.1))]
    StepLimit(usize, LimitCheckpoint),
    #[error("The model finished without sending its final answer with orcharness.say().")]
    MissingFinalMessage,
    #[error("budget spent: {0}")]
    Budget(String),
    #[error("{0}")]
    InvalidBudget(String),
    #[error("turn interrupted while queued: no free slot for engine {0}")]
    Queued(String),
    #[error("turn stopped before its end: {0}")]
    Stopped(String),
    #[error("--in-place only works in a dedicated container (ORCHARNESS_KERNEL_SANDBOX=container, bench binary built with --features tbench): elsewhere, the task would change the repository without review")]
    InPlace,
    #[error("{0} is the worktree of a session: open its project")]
    TaskWorktree(std::path::PathBuf),
    #[error("{0}: a session worked in place there, its git repository is not taken up")]
    WorkedInPlace(std::path::PathBuf),
    #[error("the git configuration of {1} includes {0}, which a session confined to this folder could write (file missing, reached through a link of the folder, or unreadable configuration), and git would run it for another session. Create this file, remove the include, or open the session with full access")]
    UnholdableInclude(std::path::PathBuf, std::path::PathBuf),
    #[error("task not reopened: {0}")]
    Reopen(String),
    /// The project's folder, or the worktree of the task, deleted or moved
    /// since the task began: said as such, never as git's "cannot change to".
    #[error("{}: the session cannot go on, its messages stay readable", super::placement::missing(.0))]
    FolderGone(std::path::PathBuf),
    #[error("changes not applied: {0}")]
    Apply(String),
    #[error("plan: {0}")]
    Plan(String),
    #[error("mail: {0}")]
    Mail(String),
    #[error("goal: {0}")]
    Goal(String),
    #[error("publish refused: {0}")]
    Publish(String),
    #[error("turn {0} of this task is not finished (or orcharness stopped during that turn: reopen the session first): nothing is done during a turn")]
    TurnRunning(u32),
    #[error("{0}")]
    UnknownCheckpoint(String),
    #[error("cannot go back to the checkpoint: {0}")]
    Restore(String),
    #[error("cannot fork: {0}")]
    Fork(String),
    #[error("{0}")]
    SessionMetadata(String),
    #[error("cannot replay on the project: {0}")]
    Rebase(String),
    #[error(transparent)]
    Rules(#[from] super::rules::RulesError),
    #[error("project trust: {0}")]
    Trust(String),
    #[error("MCP servers: {0}")]
    Mcp(String),
    #[error("orchestration system: {0}")]
    System(String),
    #[error("kernel Python environment: {0}")]
    PythonEnv(String),
    #[error(transparent)]
    Transcript(#[from] orcharness_kernel_store::transcript::TranscriptError),
    #[error("data folder: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone)]
pub struct HarnessConfig {
    pub data_dir: PathBuf,
    /// `None`: discovered with `kernel::find_python`.
    pub python: Option<PathBuf>,
    pub policy: Policy,
    pub exec_timeout: Duration,
    /// Memory of each kernel and its processes (DEV-ESC-87): by default half the
    /// machine's, between 2 and 32 GiB ([`orcharness_kernel_python::KernelLimits::resolve`]).
    pub kernel_memory: Cap<u64>,
    /// CPU time of each cell, every process and core of its kernel: by default
    /// four times `exec_timeout`.
    pub cell_cpu: Cap<Duration>,
    /// Tool requests allowed per turn; engine messages and events do not count. A call
    /// that runs, a call refused by the policy or by the engine and a native permission
    /// each count; a `run_code` approval counts once, when its call arrives.
    ///
    /// What it protects: a model that loops on tool calls inside one turn, and what that
    /// spends (each call is another request on the provider, re-reading the whole context).
    /// The engines' own loops (Claude Code, Codex) have no such bound in orcharness mode.
    ///
    /// Where 64 comes from: no reason is written. The value predates this repository (it
    /// came with the extraction, commit 9e2372e, 11/11/2026) and was not measured. What the
    /// repository measures: the native-comparison campaigns of 09/11 and 26/11/2026
    /// (`tools/bench/native-comparison/results/*.json`, 126 runs) used at most 12 actions in
    /// a whole run (one or more turns), so 64 leaves five times that. Terminal-Bench tasks run for hours in one turn and
    /// the bench lifts it to 2000 (`tbench/orcharness_kernel_agent.py`).
    ///
    /// When it is reached: the last calls of the turn carry a note that says how many
    /// remain (`TOOL_CALLS_WARNING` in `turn/mod.rs`); the call past the limit is not run,
    /// the turn gets the checkpoint any turn end gets (native: only once the engine confirms
    /// its tools stopped) and fails as `turn.failed` with `reason: tool_call_limit`, its
    /// message saying what became of that checkpoint ([`LimitCheckpoint`]).
    /// Claude Code is stopped and restarted on the next message with a summary; Codex is
    /// interrupted and keeps its thread. See `docs/agents/task-runtime.md`, "Turn limits".
    ///
    /// How to change it: the CLI's `--max-tool-calls <n>`. The machine host (desktop, SSH)
    /// keeps this default: it has no setting for it.
    pub max_tool_calls: usize,
    /// Recorded with every task (`task.created`) so the journal says what ran.
    pub flags: Flags,
    /// Toolchain directories the kernel may read and run (see [`toolchain`]).
    pub toolchains: Vec<PathBuf>,
    /// MCP servers of every task, reached by the harness for the kernel's `tools`.
    pub mcp_servers: Vec<orcharness_kernel_mcp::ServerSpec>,
    /// Roots of `https://` MCP servers: the system's, unless a test trusts its own.
    pub mcp_tls: orcharness_kernel_mcp::Tls,
    /// Where remote MCP servers' OAuth credentials live: the machine's vault, set by
    /// `orcharness-kernel-host`. `None` (the CLI, the bench): no login, and a server that
    /// answers 401 is `needs_auth`.
    pub mcp_credentials: Option<std::sync::Arc<dyn orcharness_kernel_mcp::CredentialStore>>,
    /// The Client ID Metadata Document orcharness publishes for OAuth, used as the
    /// `client_id` where an authorization server takes one; `None` until one is hosted.
    pub mcp_client_metadata_url: Option<String>,
    /// MCP servers declared in files (DEV-ESC-64): the user's `mcp.json` of the data
    /// directory and a trusted project's `.mcp.json`, read for each task by
    /// [`super::Harness::attach_mcp`]. Off for the CLI and the bench, which take `--mcp`.
    pub declared_mcp: bool,
    /// The user's MCP servers each agent keeps itself, read for its own engine when
    /// `declared_mcp` is on ([`super::native_mcp_files`]); empty reads none.
    pub native_mcp: Vec<super::NativeMcp>,
    /// OpenCode's global files, the later winning a name, read for every task when
    /// `declared_mcp` is on ([`super::opencode_mcp_files`]); empty reads none.
    pub opencode_mcp: Vec<PathBuf>,
    /// Where `${VAR}` of a declared server is read: the machine, unless a test fixes it.
    pub mcp_variables: super::McpVariables,
    /// The user's rules file, read for every task besides the project's
    /// (`user_rules_path`); `None` reads only the project's, as the CLI and the bench do.
    pub user_rules: Option<PathBuf>,
    /// The user's files Claude Code and Codex read natively, each given to its own engine
    /// only ([`super::native_user_rules`]); empty, as for the CLI and the bench, reads none.
    pub native_user_rules: Vec<super::NativeUserRules>,
    /// The user's skills folder, for every task besides the project's trusted skills
    /// (`user_skills_path`); `None` loads only the project's, as the CLI and the bench do.
    pub user_skills: Option<PathBuf>,
    /// The skills folders Claude Code and Codex read natively, each read for its own
    /// engine in place of `user_skills` when it is there ([`super::native_user_skills`]);
    /// empty, as for the CLI and the bench, reads none.
    pub native_user_skills: Vec<super::NativeUserSkills>,
    /// The user's agents folder (`user_agents_path`), besides the project's trusted agents
    /// and those shipped with orcharness; `None` for the CLI and the bench, which cannot delegate.
    pub user_agents: Option<PathBuf>,
    /// The user's context hooks (`user_hooks_path`, orcharness #189); `None` runs none, as
    /// for the CLI and the bench.
    pub user_hooks: Option<PathBuf>,
    /// The budget of each new task (DEV-ESC-32), journaled in its `budget.set`; empty
    /// for none. A worker takes its coordinator's instead.
    pub budget: super::Budget,
    /// A locally installed, confined and metered mission executor.
    #[cfg(feature = "orchestration")]
    pub mission_executor: Option<std::sync::Arc<dyn super::MissionExecutor>>,
    /// Turns that may run at once per engine (registry id, [`crate::engine::Engine::id`]);
    /// an engine absent from it has no limit. Beyond, a turn waits in line.
    pub max_agents: BTreeMap<String, usize>,
    /// What orcharness's Python environment is made of and where its wheels come
    /// from: the embedded lock from pypi.org, unless a test makes its own offline.
    pub python_env: orcharness_kernel_python::python_env::Recipe<'static>,
    /// Options of the command that opened the harness that `task.created` does not
    /// otherwise say (the CLI's `--workers`, its API key's variable name, never a
    /// value), journaled there as `runOptions` when not empty. Empty for the host.
    pub run_options: serde_json::Map<String, serde_json::Value>,
    /// The machine's vault, where the secret broker reads identities' credentials
    /// (flag `secrets.broker`); `None`: every `orcharness.service` call is refused.
    pub secret_store: Option<std::sync::Arc<dyn super::SecretStore>>,
    pub web_fetch: Option<super::web::Fetch>,
    pub web_search_fallback: Option<super::web::SearchFallback>,
    /// Removes secret-bearing native sessions from an engine's shared store.
    pub native_session_cleanup: Option<super::resume::NativeSessionCleanup>,
    /// Engines on standby, absent from this build, as `(id, name)`: a task that ran on
    /// one never reopens ([`super::Harness::refuse_standby`]). Empty: none.
    pub standby_engines: &'static [(&'static str, &'static str)],
}

/// What became of the checkpoint of a turn stopped by the tool-call limit, for its message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimitCheckpoint {
    /// Not settled yet: the turn has not reached its checkpoint.
    Pending,
    /// Made, as at any end of turn; a background command still running may change files
    /// after it (`kernel.jobs`, which outlive the turn).
    Created { jobs_running: bool },
    /// Skipped: the native engine did not confirm its own tools stopped.
    Unconfirmed,
    /// Tried and failed.
    Failed,
}

fn step_limit_message(max: usize, checkpoint: LimitCheckpoint) -> String {
    let kept = match checkpoint {
        LimitCheckpoint::Pending => "",
        LimitCheckpoint::Created {
            jobs_running: false,
        } => " The files written so far are in the turn's checkpoint.",
        LimitCheckpoint::Created { jobs_running: true } => {
            " Turn checkpoint made, but a background command was still running: what it writes next is not in it."
        }
        LimitCheckpoint::Unconfirmed => {
            " No checkpoint: the stop of the engine's tools is not confirmed, files may still change."
        }
        LimitCheckpoint::Failed => {
            " The turn checkpoint failed: the files stay in the worktree, without a checkpoint."
        }
    };
    format!(
        "Turn stopped: the model reached the limit of {max} tool calls in a turn.{kept} Send a message for it to go on."
    )
}

impl HarnessError {
    /// The same error, with what became of the turn's checkpoint when the tool-call limit
    /// stopped it.
    pub(super) fn with_limit_checkpoint(mut self, checkpoint: LimitCheckpoint) -> Self {
        if let Self::StepLimit(_, kept) = &mut self {
            *kept = checkpoint;
        }
        self
    }

    /// Why a turn failed, in `turn.failed`, when it is one orcharness decided.
    pub fn reason(&self) -> Option<&'static str> {
        match self {
            Self::Budget(_) => Some("budget"),
            Self::MissingFinalMessage => Some("missing_final_message"),
            Self::StepLimit(..) => Some("tool_call_limit"),
            Self::Queued(_) | Self::Stopped(_) => Some("interrupted"),
            _ => None,
        }
    }
}

/// Checks a toolchain directory before the kernel may read it: an existing
/// directory, resolved, that is neither the home directory nor one of its
/// parents (that would reopen everything the sandbox denies), nor holds the
/// data directory, nor sits in a known secret store.
pub fn toolchain(dir: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let resolved = orcharness_kernel_platform::canonicalize(dir)
        .map_err(|e| format!("toolchain {}: {e}", dir.display()))?;
    if !resolved.is_dir() {
        return Err(format!("toolchain {}: not a folder", resolved.display()));
    }
    let home = orcharness_kernel_platform::home_dir()
        .and_then(|h| orcharness_kernel_platform::canonicalize(&h).ok());
    let data = orcharness_kernel_platform::canonicalize(data_dir)
        .unwrap_or_else(|_| data_dir.to_path_buf());
    let too_wide = home.as_ref().is_some_and(|h| h.starts_with(&resolved))
        || data.starts_with(&resolved)
        || resolved.starts_with(&data)
        || resolved.parent().is_none();
    let secret = home.as_ref().is_some_and(|h| {
        crate::taint::SECRET_STORES
            .iter()
            .any(|s| resolved.starts_with(h.join(s)))
    });
    if too_wide || secret {
        return Err(format!(
            "toolchain {} refused: it would open the home folder, orcharness's data or a secret store to the kernel",
            resolved.display()
        ));
    }
    Ok(resolved)
}

impl HarnessConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            python: None,
            policy: Policy::default(),
            // The cell's wall time, from its dispatch, paused while a host call blocks (a
            // card, a `wait`). At expiry the kernel gets SIGINT: a cell that stops returns
            // `interrupted`; one that goes on 2 s more (`interrupt_grace`) has its kernel
            // killed, and the model reads `timed_out`. No reason for 60 s is written here: it
            // was already in the snapshot imported at the extraction (commit 9e2372e). The CLI
            // sets it with `--cell-timeout`; the host keeps 60 s.
            exec_timeout: Duration::from_secs(60),
            kernel_memory: Cap::Default,
            cell_cpu: Cap::Default,
            max_tool_calls: 64,
            flags: Flags::default(),
            toolchains: Vec::new(),
            mcp_servers: Vec::new(),
            mcp_tls: orcharness_kernel_mcp::Tls::default(),
            mcp_credentials: None,
            mcp_client_metadata_url: None,
            declared_mcp: false,
            mcp_variables: super::McpVariables::default(),
            user_rules: None,
            native_user_rules: Vec::new(),
            user_skills: None,
            native_mcp: Vec::new(),
            opencode_mcp: Vec::new(),
            native_user_skills: Vec::new(),
            user_agents: None,
            user_hooks: None,
            budget: super::Budget::default(),
            #[cfg(feature = "orchestration")]
            mission_executor: None,
            max_agents: BTreeMap::new(),
            python_env: orcharness_kernel_python::python_env::Recipe::standard(),
            run_options: serde_json::Map::new(),
            secret_store: None,
            web_fetch: None,
            web_search_fallback: None,
            native_session_cleanup: None,
            standby_engines: &[],
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessStatus {
    pub python: Option<String>,
    pub sandbox: Option<&'static str>,
    pub data_dir: String,
}

#[cfg(test)]
mod tests {
    use super::toolchain;

    #[test]
    fn a_toolchain_never_opens_the_home_or_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let bin = dir.path().join("tools/bin");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        assert_eq!(
            toolchain(&bin, &data).unwrap(),
            orcharness_kernel_platform::canonicalize(&bin).unwrap()
        );
        let home = orcharness_kernel_platform::home_dir().unwrap();
        let parent = home.parent().unwrap().to_path_buf();
        for refused in [
            home,
            parent,
            "/".into(),
            data.clone(),
            dir.path().to_path_buf(),
        ] {
            let error = toolchain(&refused, &data).unwrap_err();
            assert!(error.contains("refused"), "{}: {error}", refused.display());
        }
        assert!(toolchain(&dir.path().join("absent"), &data).is_err());
    }
}
