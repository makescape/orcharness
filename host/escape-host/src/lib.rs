//! The harness as a host: in the Tauri main process as the reference schema puts it
//! (`harness/docs/schema-escape-v2.png`), in `escaped` beside the window, or in
//! `escape-server` on a machine reached over SSH. Commands in, events out; neither
//! side of it knows about Tauri.
//!
//! - [`hub`]: the channel and the projection of committed journal events
//! - [`approver`]: permission cards answered in the window, refused by default
//! - [`session`]: one thread per task, one turn at a time
//! - [`engine_restart`]: a session's engine started again when its process ended
//! - [`workers`]: the sessions of the workers a coordinator starts (`spawn_task`)
//! - [`engines`]: Codex and Claude, connected like the harness CLI
//! - [`accounts`]: engine accounts and their quota windows
//! - [`install`]: the pinned Codex, or an ACP agent's release, for a machine that has none
//! - [`engine_setup`]: installing an engine, and the providers of an ACP agent (OpenCode)
//! - [`compat`]: the compatibility manifest of the engines' programs (DEV-ESC-82)
//! - [`programs`]: which program of an engine runs on this machine, and escape's copies
//! - [`maintenance`]: who installed an engine's program, its last version, its update
//! - [`activity`]: turns and tokens per day, read from the journal
//! - [`changes`]: the diff of a task, base to latest checkpoint
//! - [`checkpoints`]: a task back to one of its checkpoints, or a new task from one
//! - [`files`], [`explorer`]: a file or a folder of a task, read without following a link
//! - [`trust`]: the user's trust in what a project declares, read and revoked from « Réglages »
//! - [`mcp`]: the machine's and its projects' MCP servers, for « Réglages → MCP »
//! - [`places`]: how many turns of each engine run at once, for « Exécution et file »
//! - [`schedules`]: ordinary tasks started at the times of `schedules.json` (flag `schedules`)
//! - [`secret_identities`]: the values of the secret broker's identities, in the machine's vault
//! - [`api`]: the DTOs and input checks of that surface
//! - [`rpc`]: the same surface as JSON lines, for `escape-server` and `escaped`
//! - [`daemon`]: those daemons, their socket, gate and clients (DEV-ESC-46)

pub mod logins;
mod reads;
mod sessions;

use crate::approver::UiApprover;
use crate::hub::Hub;
use escape_core::flags::{Flags, FLAGS_ENV};
use escape_core::{Harness, HarnessConfig};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use escape_core::harness::placement as workspace;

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
pub mod fallback;
pub mod files;
pub mod hub;
pub mod install;
pub mod maintenance;
pub mod mcp;
pub mod model_catalog;
pub mod modules;
pub mod places;
pub mod programs;
pub mod providers;
pub mod rebase;
pub mod rpc;
pub mod schedules;
pub mod secret_identities;
pub mod session;
pub mod trust;
pub mod workers;

/// Overrides the data directory (tests, a second profile).
pub const DATA_ENV: &str = "ESCAPE_HARNESS_DATA";
/// A card left unanswered this long is refused.
const CARD_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// Same directory as `escape-harness`, so logins and the journal are shared.
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os(DATA_ENV) {
        return dir.into();
    }
    escape_platform::default_data_dir()
}

struct Ready {
    harness: Arc<Harness>,
    hub: Arc<Hub>,
    approver: Arc<UiApprover>,
    data_dir: PathBuf,
    flags: Flags,
    /// Shared with the workers of the coordinators, which add their sessions.
    sessions: workers::Sessions,
    /// Tasks being deleted, restored or forked: neither started, resumed nor sent to
    /// until it is over.
    held: Mutex<HashMap<String, sessions::Hold>>,
    /// What runs on an account, by provider and account (`claude:travail-1`):
    /// one sign-in, sign-out or removal at a time (`logins::AccountOp`).
    logins: Mutex<HashMap<String, logins::AccountOp>>,
    /// One read or change of `providers.json` at a time (`providers`).
    providers: Mutex<()>,
    /// One installation at a time, and the request to stop it.
    installing: AtomicBool,
    install_cancelled: AtomicBool,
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
        let env = std::env::var(FLAGS_ENV).ok();
        let flags = Flags::load(&data_dir, env.as_deref(), &[]).map_err(|e| e.to_string())?;
        let hub = Arc::new(Hub::default());
        let approver = Arc::new(UiApprover::new(Arc::clone(&hub), CARD_TIMEOUT));
        let mut config = HarnessConfig::new(&data_dir);
        config.flags = flags.clone();
        // The user's rules of this machine, besides each project's.
        config.user_rules = escape_core::harness::user_rules_path();
        // MCP servers of `mcp.json` in the data directory and of trusted projects (DEV-ESC-64).
        config.declared_mcp = true;
        config.user_skills = escape_core::harness::user_skills_path();
        // The user's declared agents, for `delegate(agent=…)` (DEV-ESC-70).
        config.user_agents = escape_core::harness::user_agents_path();
        // Turns each engine may run at once, kept by « Exécution et file » (DEV-ESC-45).
        let limits = places::read(&data_dir);
        if let Some(error) = limits.error() {
            eprintln!("[escape] {error}");
        }
        config.max_agents = limits.applied().clone();
        // The identities' credentials of the secret broker, in the instances' vault.
        config.secret_store = Some(Arc::new(secret_identities::VaultStore(
            providers::vault::Vault::for_machine(&data_dir),
        )));
        let harness =
            Harness::open(config, approver.clone(), hub.clone()).map_err(|e| e.to_string())?;
        // The back office reads the journal through it. Without it the app works the same;
        // another launch, or `escape-harness api serve`, may already hold the socket.
        if let Err(error) = escape_api::serve_in_background(&data_dir) {
            eprintln!("[escape] API locale non démarrée : {error}");
        }
        // The compatibility manifest online, when an address is set: nothing waits for it.
        compat::refresh_in_background(&data_dir);
        model_catalog::start(&data_dir);
        Ok(Ready {
            harness: Arc::new(harness),
            hub,
            approver,
            data_dir,
            flags,
            sessions: Arc::default(),
            held: Mutex::default(),
            logins: Mutex::default(),
            providers: Mutex::default(),
            installing: AtomicBool::new(false),
            install_cancelled: AtomicBool::new(false),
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

    /// Prepares escape's Python environment for the kernels (DEV-ESC-83) on a thread of
    /// its own, never in a turn: a download of about 30 s the first time, nothing once it
    /// is there. Until it is complete, a new task takes the machine's Python and its
    /// engine is told so. Called by the window, `escaped` and `escape-server` when they
    /// open; not by `open`, which tests call without a network.
    pub fn prepare_python_env_in_background(&self) {
        let Ok(ready) = self.ready_ref() else {
            return;
        };
        let harness = Arc::clone(&ready.harness);
        let spawned = std::thread::Builder::new()
            .name("python-env".into())
            .spawn(move || match harness.prepare_python_env() {
                Ok(escape_core::harness::PythonEnvOutcome::Ready(prepared))
                    if prepared.installed =>
                {
                    eprintln!(
                        "[escape] environnement Python du kernel prêt en {} s : {}",
                        prepared.duration.as_secs(),
                        prepared.env.dir.display()
                    )
                }
                Ok(_) => {}
                // Journaled (`python.env`): kernels keep the machine's Python.
                Err(error) => eprintln!("[escape] {error}"),
            });
        if let Err(error) = spawned {
            eprintln!("[escape] environnement Python non préparé : {error}");
        }
    }
}

pub mod opencode_native;
