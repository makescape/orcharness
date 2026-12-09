//! What the harness is opened with, what it reports, and how it fails.
use crate::engine::EngineError;
use crate::flags::Flags;
use crate::permissions::Policy;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use termorcharness_git::GitError;
use termorcharness_kernel::{Cap, KernelError};
use termorcharness_store::journal::JournalError;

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
    #[error("la tâche {0} existe déjà")]
    TaskExists(String),
    #[error("{0}")]
    Toolchain(String),
    /// Said in the thread as the turn's failure: what stopped, what became of the
    /// checkpoint, what to do.
    #[error("{}", step_limit_message(*.0, *.1))]
    StepLimit(usize, LimitCheckpoint),
    #[error("Le modèle a terminé sans envoyer sa réponse finale avec termorcharness.say().")]
    MissingFinalMessage,
    #[error("budget épuisé : {0}")]
    Budget(String),
    #[error("{0}")]
    InvalidBudget(String),
    #[error("tour interrompu en file d'attente : aucune place libre pour le moteur {0}")]
    Queued(String),
    #[error("tour arrêté avant sa fin : {0}")]
    Stopped(String),
    #[error("--in-place ne sert que dans un conteneur dédié (TERMORCHARNESS_SANDBOX=container, binaire de banc compilé avec --features tbench) : ailleurs, la tâche changerait le dépôt sans revue")]
    InPlace,
    #[error("{0} est le worktree d'une session : ouvre son projet")]
    TaskWorktree(std::path::PathBuf),
    #[error("{0} : une session y a travaillé sur place, son dépôt git n'est pas repris")]
    WorkedInPlace(std::path::PathBuf),
    #[error("la configuration git de {1} inclut {0}, qu'une session confinée dans ce dossier pourrait écrire (fichier absent, atteint par un lien du dossier, ou configuration illisible), et git l'exécuterait pour une autre session. Crée ce fichier, retire l'inclusion, ou ouvre la session en accès complet")]
    UnholdableInclude(std::path::PathBuf, std::path::PathBuf),
    #[error("tâche non rouverte : {0}")]
    Reopen(String),
    /// The project's folder, or the worktree of the task, deleted or moved
    /// since the task began: said as such, never as git's « cannot change to ».
    #[error("{} : la session ne peut plus continuer, ses messages restent lisibles", super::placement::missing(.0))]
    FolderGone(std::path::PathBuf),
    #[error("changements non appliqués : {0}")]
    Apply(String),
    #[error("plan : {0}")]
    Plan(String),
    #[error("messagerie : {0}")]
    Mail(String),
    #[error("objectif : {0}")]
    Goal(String),
    #[error("publication refusée : {0}")]
    Publish(String),
    #[error("le tour {0} de cette tâche n'est pas fini (ou termorcharness s'est arrêté pendant ce tour : rouvre la session d'abord) : rien n'est fait pendant un tour")]
    TurnRunning(u32),
    #[error("{0}")]
    UnknownCheckpoint(String),
    #[error("retour au checkpoint impossible : {0}")]
    Restore(String),
    #[error("fork impossible : {0}")]
    Fork(String),
    #[error("{0}")]
    SessionMetadata(String),
    #[error("reprise sur le projet impossible : {0}")]
    Rebase(String),
    #[error(transparent)]
    Rules(#[from] super::rules::RulesError),
    #[error("confiance du projet : {0}")]
    Trust(String),
    #[error("serveurs MCP : {0}")]
    Mcp(String),
    #[error("système d’orchestration : {0}")]
    System(String),
    #[error("environnement Python du kernel : {0}")]
    PythonEnv(String),
    #[error(transparent)]
    Transcript(#[from] termorcharness_store::transcript::TranscriptError),
    #[error("dossier de données : {0}")]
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
    /// machine's, between 2 and 32 GiB ([`termorcharness_kernel::KernelLimits::resolve`]).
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
    /// The engines' own loops (Claude Code, Codex) have no such bound in termorcharness mode.
    ///
    /// Where 64 comes from: no reason is written. The value predates this repository (it
    /// came with the extraction, commit 9e2372e, 11/11/2026) and was not measured. What the
    /// repository measures: the native-comparison campaigns of 09/11 and 26/11/2026
    /// (`tools/bench/native-comparison/results/*.json`, 126 runs) used at most 12 actions in
    /// a whole run (one or more turns), so 64 leaves five times that. Terminal-Bench tasks run for hours in one turn and
    /// the bench lifts it to 2000 (`tbench/termorcharness_agent.py`).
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
    pub mcp_servers: Vec<termorcharness_mcp::ServerSpec>,
    /// Roots of `https://` MCP servers: the system's, unless a test trusts its own.
    pub mcp_tls: termorcharness_mcp::Tls,
    /// Where remote MCP servers' OAuth credentials live: the machine's vault, set by
    /// `termorcharness-host`. `None` (the CLI, the bench): no login, and a server that
    /// answers 401 is `needs_auth`.
    pub mcp_credentials: Option<std::sync::Arc<dyn termorcharness_mcp::CredentialStore>>,
    /// The Client ID Metadata Document termorcharness publishes for OAuth, used as the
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
    /// and those shipped with termorcharness; `None` for the CLI and the bench, which cannot delegate.
    pub user_agents: Option<PathBuf>,
    /// The user's context hooks (`user_hooks_path`, termorcharness #189); `None` runs none, as
    /// for the CLI and the bench.
    pub user_hooks: Option<PathBuf>,
    /// The budget of each new task (DEV-ESC-32), journaled in its `budget.set`; empty
    /// for none. A worker takes its coordinator's instead.
    pub budget: super::Budget,
    /// Turns that may run at once per engine (registry id, [`crate::engine::Engine::id`]);
    /// an engine absent from it has no limit. Beyond, a turn waits in line.
    pub max_agents: BTreeMap<String, usize>,
    /// What termorcharness's Python environment is made of and where its wheels come
    /// from: the embedded lock from pypi.org, unless a test makes its own offline.
    pub python_env: termorcharness_kernel::python_env::Recipe<'static>,
    /// Options of the command that opened the harness that `task.created` does not
    /// otherwise say (the CLI's `--workers`, its API key's variable name, never a
    /// value), journaled there as `runOptions` when not empty. Empty for the host.
    pub run_options: serde_json::Map<String, serde_json::Value>,
    /// The machine's vault, where the secret broker reads identities' credentials
    /// (flag `secrets.broker`); `None`: every `termorcharness.service` call is refused.
    pub secret_store: Option<std::sync::Arc<dyn super::SecretStore>>,
    pub web_fetch: Option<super::web::Fetch>,
    pub web_search_fallback: Option<super::web::SearchFallback>,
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
        } => " Les fichiers écrits jusque-là sont dans le checkpoint du tour.",
        LimitCheckpoint::Created { jobs_running: true } => {
            " Checkpoint du tour fait, mais une commande de fond tournait encore : ce qu'elle écrit ensuite n'y est pas."
        }
        LimitCheckpoint::Unconfirmed => {
            " Aucun checkpoint : l'arrêt des outils du moteur n'est pas confirmé, des fichiers peuvent encore changer."
        }
        LimitCheckpoint::Failed => {
            " Le checkpoint du tour a échoué : les fichiers restent dans le worktree, sans checkpoint."
        }
    };
    format!(
        "Tour arrêté : le modèle a atteint la limite de {max} appels d'outil dans un tour.{kept} Envoie un message pour qu'il continue."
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

    /// Why a turn failed, in `turn.failed`, when it is one termorcharness decided.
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
    let resolved = termorcharness_platform::canonicalize(dir)
        .map_err(|e| format!("chaîne d'outils {} : {e}", dir.display()))?;
    if !resolved.is_dir() {
        return Err(format!(
            "chaîne d'outils {} : pas un dossier",
            resolved.display()
        ));
    }
    let home = termorcharness_platform::home_dir()
        .and_then(|h| termorcharness_platform::canonicalize(&h).ok());
    let data =
        termorcharness_platform::canonicalize(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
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
            "chaîne d'outils {} refusée : elle ouvrirait au kernel le dossier personnel, les données de termorcharness ou un magasin de secrets",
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
            mcp_tls: termorcharness_mcp::Tls::default(),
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
            max_agents: BTreeMap::new(),
            python_env: termorcharness_kernel::python_env::Recipe::standard(),
            run_options: serde_json::Map::new(),
            secret_store: None,
            web_fetch: None,
            web_search_fallback: None,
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
            termorcharness_platform::canonicalize(&bin).unwrap()
        );
        let home = termorcharness_platform::home_dir().unwrap();
        let parent = home.parent().unwrap().to_path_buf();
        for refused in [
            home,
            parent,
            "/".into(),
            data.clone(),
            dir.path().to_path_buf(),
        ] {
            let error = toolchain(&refused, &data).unwrap_err();
            assert!(error.contains("refusée"), "{} : {error}", refused.display());
        }
        assert!(toolchain(&dir.path().join("absent"), &data).is_err());
    }
}
