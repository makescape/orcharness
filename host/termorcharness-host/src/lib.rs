//! The harness as a host: in a client's own process, in `termorcharnessd` beside it, or in
//! `termorcharness-server` on a machine reached over SSH. Commands in, events out; it
//! knows nothing of the client's interface.
//!
//! - [`hub`]: the channel and the projection of committed journal events
//! - [`approver`]: permission cards answered in the window, refused by default
//! - [`session`]: one thread per task, one turn at a time
//! - `prepare`: a session set up before its first message, and removed when unused
//! - [`engine_restart`]: a session's engine started again when its process ended
//! - [`workers`]: the sessions of the workers a coordinator starts (`spawn_task`)
//! - [`engines`]: Codex and Claude, connected like the harness CLI
//! - [`accounts`]: engine accounts and their quota windows
//! - [`install`]: the pinned Codex, or an ACP agent's release, for a machine that has none
//! - [`engine_setup`]: installing an engine, and the providers of an ACP agent (OpenCode)
//! - [`compat`]: the compatibility manifest of the engines' programs (DEV-ESC-82)
//! - [`programs`]: which program of an engine runs on this machine, and termorcharness's copies
//! - [`maintenance`]: who installed an engine's program, its last version, its update
//! - [`activity`]: turns and tokens per day, read from the journal
//! - [`changes`]: the diff of a task, base to latest checkpoint
//! - [`checkpoints`]: a task back to one of its checkpoints, or a new task from one
//! - [`files`], [`explorer`]: a file or a folder of a task, read without following a link
//! - [`trust`]: the user's trust in what a project declares, read and revoked from « Réglages »
//! - [`mcp`]: the machine's and its projects' MCP servers, for « Réglages → MCP »
//! - [`places`]: how many turns of each engine run at once, for « Exécution et file »
//! - [`reset`]: factory reset admission, durable recovery, quarantine and purge
//! - [`secret_identities`]: the values of the secret broker's identities, in the machine's vault
//! - [`api`]: the DTOs and input checks of that surface
//! - [`rpc`]: the same surface as JSON lines, for `termorcharness-server` and `termorcharnessd`
//! - [`daemon`]: those daemons, their socket, gate and clients (DEV-ESC-46)

pub mod logins;
mod reads;
mod sessions;
mod web;

/// Install the machine-side web services. The core still enforces the task flag.
pub fn configure_web(config: &mut HarnessConfig) {
    config.web_fetch = Some(web::fetch);
    config.web_search_fallback = Some(engines::web_search_fallback);
}

use crate::approver::UiApprover;
use crate::hub::Hub;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use termorcharness_core::flags::{Flag, Flags, FLAGS_ENV};
use termorcharness_core::{Harness, HarnessConfig};

pub use termorcharness_core::harness::placement as workspace;

pub mod accounts;
pub mod activity;
pub mod api;
pub mod approver;
pub mod attachments;
pub mod browse;
pub mod changes;
pub mod checkpoints;
pub mod compat;
pub mod daemon;
pub mod engine_restart;
pub mod engine_setup;
pub mod engines;
pub mod explorer;
pub mod files;
pub mod hub;
pub mod install;
mod mail;
pub mod maintenance;
pub mod mcp;
pub mod model_catalog;
pub mod modules;
pub mod places;
mod prepare;
pub mod programs;
pub mod providers;
pub mod rebase;
pub mod reset;
pub mod rpc;
pub mod secret_identities;
pub mod session;
mod systems;
pub mod trust;
pub mod workers;

#[cfg(all(test, unix))]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;

/// Overrides the data directory (tests, a second profile).
pub const DATA_ENV: &str = "TERMORCHARNESS_DATA";
/// A card left unanswered this long is refused.
const CARD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Same directory as `termorcharness`, so logins and the journal are shared.
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DATA_ENV) {
        return dir.into();
    }
    termorcharness_platform::default_data_dir()
}

struct Ready {
    reset: Arc<reset::gate::Machine>,
    reset_data_dir: PathBuf,
    harness: Arc<Harness>,
    hub: Arc<Hub>,
    approver: Arc<UiApprover>,
    data_dir: PathBuf,
    flags: Flags,
    /// Shared with the workers of the coordinators, which add their sessions.
    sessions: workers::Sessions,
    /// Tasks being deleted, restored or forked: neither started, resumed nor sent to
    /// until it is over.
    held: Arc<Mutex<HashMap<String, sessions::Hold>>>,
    /// The tasks prepared ahead of their first message (`harness_prepare`).
    prepared: Arc<prepare::Book>,
    postman: Arc<mail::Postman>,
    /// What runs on an account, by provider and account (`claude:travail-1`):
    /// one sign-in, sign-out or removal at a time (`logins::AccountOp`).
    logins: Mutex<HashMap<String, logins::AccountOp>>,
    /// One read or change of `providers.json` at a time (`providers`).
    providers: Mutex<()>,
    /// One installation at a time, and the request to stop it.
    installing: AtomicBool,
    install_cancelled: AtomicBool,
    #[cfg(test)]
    reset_login: Mutex<Option<logins::LoginRunner>>,
    /// The engine limits of the machine, as applied (DEV-ESC-45).
    limits: places::SharedLimits,
    /// The updates of the engines' programs running here (DEV-ESC-82): shared with the
    /// workers, whose turns wait for them too.
    updates: Arc<maintenance::Updates>,
}

/// The harness, or why it could not open: the window then stays on the mock.
pub struct HarnessHost(Result<Ready, String>);

impl HarnessHost {
    pub fn open(data_dir: PathBuf) -> Self {
        Self(Self::ready(data_dir))
    }

    fn ready(data_dir: PathBuf) -> Result<Ready, String> {
        let opened_data_dir = data_dir.clone();
        // Serialize opening against reset before recreating an original path.
        if let Some(parent) = data_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let data_dir = reset::canonical_original(&data_dir)?;
        let _opening_disk = reset::opening(&data_dir)?;
        if reset::pending(&data_dir)? {
            return Err("réinitialisation en attente : appelle reset::resume puis reset::finish avant d’ouvrir le harness".into());
        }
        reset::ownership::opening(&data_dir)?;
        termorcharness_platform::private_dir(&data_dir).map_err(|e| e.to_string())?;
        let data_dir =
            termorcharness_platform::canonicalize(data_dir).map_err(|e| e.to_string())?;
        let reset_data_dir = data_dir;
        let reset = reset::gate::machine(&reset_data_dir);
        let _opening = reset.enter()?;
        reset.attach(&reset_data_dir)?;
        // The local API keeps the spelling supplied by the caller: the CLI derives its
        // address from the same `--data` (a pipe name on Windows, a socket path on Unix).
        // Everything else is absolute: a relative path handed to a child (CODEX_HOME, a
        // catalog) would be read from the child's own folder. Given absolute, it keeps
        // its spelling (bindings and public paths stay stable); given relative, it is
        // resolved, since a `..` it keeps may cross a folder the sandbox hides. Reset
        // alone uses canonical identity.
        let api_data_dir = opened_data_dir;
        let data_dir = match api_data_dir.is_relative() {
            true => termorcharness_sandbox::resolve_existing(&api_data_dir)
                .map_err(|e| e.to_string())?,
            false => api_data_dir.clone(),
        };
        let env = std::env::var(FLAGS_ENV).ok();
        let flags = Flags::load(&data_dir, env.as_deref(), &[]).map_err(|e| e.to_string())?;
        let hub = Arc::new(Hub::default());
        let approver = Arc::new(UiApprover::new(Arc::clone(&hub), CARD_TIMEOUT));
        let mut config = HarnessConfig::new(&data_dir);
        config.flags = flags.clone();
        config.standby_engines = engines::STANDBY;
        configure_web(&mut config);
        // The user's rules of this machine, besides each project's: the file each agent
        // reads natively for that engine, else termorcharness's.
        config.user_rules = termorcharness_core::harness::user_rules_path();
        config.native_user_rules = termorcharness_core::harness::native_user_rules();
        // MCP servers of `mcp.json` in the data directory, of OpenCode's global files and
        // of trusted projects (DEV-ESC-64).
        config.declared_mcp = true;
        // This crate's own tests list the servers (the agents' own too, issue #149): they
        // never read the user's OpenCode, Claude Code or Codex files.
        config.native_mcp = match cfg!(test) {
            true => Vec::new(),
            false => termorcharness_core::harness::native_mcp_files(),
        };
        config.opencode_mcp = match cfg!(test) {
            true => Vec::new(),
            false => termorcharness_core::harness::opencode_mcp_files(),
        };
        config.user_skills = termorcharness_core::harness::user_skills_path();
        config.native_user_skills = termorcharness_core::harness::native_user_skills();
        // The user's declared agents, for `delegate(agent=…)` (DEV-ESC-70).
        config.user_agents = termorcharness_core::harness::user_agents_path();
        // The commands the user lists for context (termorcharness #189), never in a test.
        config.user_hooks = match cfg!(test) {
            true => None,
            false => termorcharness_core::harness::user_hooks_path(),
        };
        // Turns each engine may run at once, kept by « Exécution et file » (DEV-ESC-45).
        let limits = places::read(&data_dir);
        if let Some(error) = limits.error() {
            eprintln!("[termorcharness] {error}");
        }
        config.max_agents = limits.applied().clone();
        // The identities' credentials of the secret broker, in the instances' vault.
        config.secret_store = Some(Arc::new(secret_identities::VaultStore(
            providers::vault::Vault::for_machine(&data_dir),
        )));
        // Remote MCP servers' OAuth credentials, in the same vault.
        config.mcp_credentials = Some(Arc::new(mcp::McpVault(
            providers::vault::Vault::for_machine(&data_dir),
        )));
        let harness =
            Harness::open(config, approver.clone(), hub.clone()).map_err(|e| e.to_string())?;
        // Preseeded termorcharness configuration now has its journal; claim it only after
        // rechecking every top-level entry, before starting background writers.
        reset::ownership::opening(&reset_data_dir)?;
        // The back office reads the journal through it. Without it the app works the same;
        // another launch, or `termorcharness api serve`, may already hold the socket.
        if let Err(error) = Self::start_api(&api_data_dir, &reset) {
            eprintln!("[termorcharness] API locale non démarrée : {error}");
        }
        model_catalog::start_managed(&data_dir, &reset)?;
        // Experimental `sandbox.windows_guard`, never executed: the known preconditions of
        // the AppContainer backend that this machine does not meet, read once and written to
        // this log. It launches, grants and creates nothing, and decides nothing; with the
        // flag off (the default) nothing of it runs.
        if cfg!(windows) && flags.on(Flag::SandboxWindowsGuard) {
            // A broken stderr must not stop the host's start for an advisory line.
            let say = |sentence: &str| {
                use std::io::Write;
                let _ = writeln!(
                    std::io::stderr(),
                    "[termorcharness] sandbox.windows_guard : {sentence}"
                );
            };
            match termorcharness_sandbox::windows_preconditions(&data_dir).as_deref() {
                Some([]) => say(
                    "préconditions connues d'AppContainer réunies (lanceur trouvé, données hors \
                     de C:\\Users)",
                ),
                Some(unmet) => unmet.iter().for_each(|sentence| say(sentence)),
                None => {}
            }
        }
        // Experimental `sandbox.windows_trial_launch`, never run: one trial launch through
        // the AppContainer launcher, on a thread of its own, written to this log only. It
        // decides nothing. It ends at its own 30 s deadline, or with this process (the
        // launcher watches its parent); with the flag off (the default) nothing of it runs.
        if cfg!(windows) && flags.on(Flag::SandboxWindowsTrialLaunch) {
            // A broken stderr must not stop the host, nor its thread, for an advisory line.
            let say = |sentence: &str| {
                use std::io::Write;
                let _ = writeln!(std::io::stderr(), "[termorcharness] {sentence}");
            };
            let scratch = data_dir.join("scratch");
            let spawned = reset.spawn("sandbox-probe", move |machine| {
                let stopped = || machine.wait(std::time::Duration::ZERO);
                if let Some(sentence) =
                    termorcharness_sandbox::windows_trial_launch(&scratch, &stopped)
                {
                    say(&sentence);
                }
            });
            if let Err(error) = spawned {
                say(&format!(
                    "lancement de test AppContainer non démarré : {error}"
                ));
            }
        }
        let harness = Arc::new(harness);
        reset.register(&harness, &approver);
        let held = Arc::new(Mutex::default());
        let postman = mail::Postman::new(&harness, &reset.sessions, &reset, Arc::clone(&held));
        // What a killed harness left prepared and never used: gone before anything lists it.
        let prepared = Arc::new(prepare::Book::open(&data_dir));
        prepare::sweep(&harness, &data_dir, &prepared);
        Ok(Ready {
            harness,
            hub,
            approver,
            data_dir,
            flags,
            sessions: Arc::clone(&reset.sessions),
            reset,
            reset_data_dir,
            held,
            prepared,
            postman,
            logins: Mutex::default(),
            providers: Mutex::default(),
            installing: AtomicBool::new(false),
            install_cancelled: AtomicBool::new(false),
            #[cfg(test)]
            reset_login: Mutex::default(),
            limits: std::sync::Mutex::new(limits),
            updates: Arc::default(),
        })
    }

    /// A host that does not open, for `reason`: the window says it and runs nothing.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self(Err(reason.into()))
    }

    pub(crate) fn ready_ref(&self) -> Result<&Ready, String> {
        self.0.as_ref().map_err(Clone::clone)
    }

    /// Prepares termorcharness's Python environment for the kernels (DEV-ESC-83) on a thread of
    /// its own, never in a turn: a download of about 30 s the first time, nothing once it
    /// is there. Until it is complete, a new task takes the machine's Python and its
    /// engine is told so. Called by the window, `termorcharnessd` and `termorcharness-server` when they
    /// open; not by `open`, which tests call without a network.
    pub fn prepare_python_env_in_background(&self) {
        let Ok(ready) = self.ready_ref() else {
            return;
        };
        if !ready.flags.on(Flag::PythonEnv) {
            return;
        }
        let harness = Arc::clone(&ready.harness);
        let spawned =
            ready
                .reset
                .spawn("python-env", move |_| match harness.prepare_python_env() {
                    Ok(termorcharness_core::harness::PythonEnvOutcome::Ready(prepared))
                        if prepared.installed =>
                    {
                        eprintln!(
                            "[termorcharness] environnement Python du kernel prêt en {} s : {}",
                            prepared.duration.as_secs(),
                            prepared.env.dir.display()
                        )
                    }
                    Ok(_) => {}
                    // Journaled (`python.env`): kernels keep the machine's Python.
                    Err(error) => eprintln!("[termorcharness] {error}"),
                });
        if let Err(error) = spawned {
            eprintln!("[termorcharness] environnement Python non préparé : {error}");
        }
    }
}
