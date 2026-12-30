//! The engines a desktop session can drive, connected like the harness CLI
//! does it: same data directory, so the same logins and pinned binaries.
//!
//! [`ENGINES`] is their registry: an engine is its crate plus one entry here, and an
//! ACP agent one entry of `orcharness_kernel_engine_acp::AGENTS`, made into an entry by [`acp`].
//! The window reads the entries (`harness_engines`) instead of a list of its own,
//! sub-agents may run on any of them their session's isolation allows, and the rest of the host only asks an
//! [`EngineChoice`] what it can do, never which engine it is.
pub(crate) mod acp;
#[cfg(feature = "agy")]
mod acp_native;
mod contracts;
mod grok;
mod isolation;
mod openrouter;

pub use isolation::Isolation;
pub(crate) use openrouter::{compatible as compatible_engine, Target as ApiTarget};

pub(crate) use acp::config as acp_config;
#[cfg(all(test, unix))]
pub(crate) use acp::{scripted, scripted_with, unsandboxed};

use crate::programs::{self, Choice, Machine, Managed, ProgramSpec};
use orcharness_kernel_core::engine::{engine_sandbox, Capabilities, Engine, ModelInfo};
use orcharness_kernel_core::engine_env::SecretEnv;
use orcharness_kernel_core::flags::Flags;
use orcharness_kernel_core::harness::AgentSource;
use orcharness_kernel_core::permissions::{Confinement, PermissionMode};
use orcharness_kernel_engine_claude::accounts as claude_accounts;
use orcharness_kernel_engine_claude::engine::ClaudeEngine;
use orcharness_kernel_engine_claude::{auth as claude_auth, ClaudeConfig, Mode as ClaudeMode};
use orcharness_kernel_engine_codex::accounts as codex_accounts;
use orcharness_kernel_engine_codex::engine::CodexEngine;
use orcharness_kernel_engine_codex::{CodexConfig, Mode as CodexMode};
use serde::ser::{SerializeStruct, Serializer};
use serde::Serialize;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

/// An account of an engine with several, as the window lists it: id, name, never a
/// secret. The shape of Claude Code's accounts; Codex's are made into it.
pub use orcharness_kernel_engine_claude::accounts::Account as EngineAccount;
/// The account an engine runs on, named in the commands and the journal; `default`
/// for an engine without accounts. The same ids for Claude Code and Codex (`default`,
/// `cli`, lowercase slugs): only the engine tells two homonymous accounts apart.
pub use orcharness_kernel_engine_claude::accounts::AccountId;

/// How long Codex, Claude Code or an ACP agent may take before orcharness gives up on
/// its turn, as in the CLI (`--turn-timeout`, 900 by default).
///
/// - Measures: the engine's own time, from the prompt (`start_turn`, a continuation) and
///   again from each tool result orcharness sends back; a cell, a card or a `delegate`
///   waited on is not counted. Once it is spent and the prompt accepted, a turn whose model
///   still writes (each engine's closed list of activity) is cut only after
///   [`orcharness_kernel_core::engine::ACTIVITY_WINDOW`] (300 s) without it, and at the latest at
///   [`orcharness_kernel_core::engine::ACTIVITY_CEILING`] (4) turn timeouts: a silent turn is cut
///   at the same instant as before.
/// - Origin: no reason is written in this repository; the value was already in the snapshot
///   imported when it was extracted (commit 9e2372e, 11/11/2026). The CLI has the same default.
/// - At expiry: Claude Code is interrupted ("tour Claude de plus de 900 s : interrompu"),
///   its session kept once the interrupt is confirmed, else stopped as a cap; an ACP agent is cancelled and stopped as a cap, Codex gets
///   `turn/interrupt` and keeps its thread.
///   The turn fails; the host starts a stopped engine again at the next message, without
///   counting a crash ([`orcharness_kernel_core::engine_exit::RestartBudget`]).
/// - Changed: here, for the desktop, `orcharness-kerneld` and `orcharness-kernel-server` alike; the
///   machine host has no setting. Once the provider took the prompt, a requested stop does
///   not wait for it (`STOP_POLL`).
const TURN_TIMEOUT: Duration = Duration::from_secs(900);

/// Who an engine runs as: an account of its own book, or, for a provider instance with
/// its own home (an API key, `providers`), that home and the secret variables read from
/// the machine's vault. Its `Debug` names the variables, never their values.
#[derive(Debug, Clone, Default)]
pub struct EngineIdentity {
    /// Account in the engine's own book, or the default for an independent instance.
    pub account: AccountId,
    /// The instance's own home (`instances/<id>/`): the engine runs there, never on an
    /// account folder, so a subscription login never serves an instance by mistake.
    pub home: Option<PathBuf>,
    /// Set last on the engine's cleaned environment (`ClaudeConfig::secret_env`), under
    /// the engine's own names for them.
    pub secret_env: SecretEnv,
    /// Where an instance billed to the API sends its requests; `None`: its account's
    /// provider, or the engine's direct API.
    pub endpoint: Option<crate::providers::Endpoint>,
    /// The default account may run on the CLI's login while it has none of its own: on
    /// the engine's main instance, named or not (`providers::Bound::cli_fallback`), never
    /// on another instance or account the window or a client chose.
    pub cli_fallback: bool,
}

impl EngineIdentity {
    /// An account of the engine's book, nothing more.
    pub fn account(account: AccountId) -> Self {
        Self {
            account,
            ..Self::default()
        }
    }
}

/// What [`Entry::connect`] gets, once the parts common to every engine are done.
pub struct Connection<'a> {
    /// Effective feature flags for this task.
    pub flags: &'a Flags,
    /// Provider instance and account already bound for the launch.
    pub identity: &'a EngineIdentity,
    /// Local orcharness data directory.
    pub data_dir: &'a Path,
    /// Actions and features offered to the engine in its instructions.
    pub capabilities: Capabilities,
    /// Process sandbox profile, when the engine is confined.
    pub sandbox: Option<orcharness_kernel_sandbox::EngineSandbox>,
    /// Task working directory to open its session in.
    pub worktree: &'a Path,
    /// Extra instructions for this session, such as a resume recap.
    pub notes: Option<String>,
    /// The task's project rules (`Task::rules`), the same block for every engine.
    pub rules: Option<String>,
    /// The program chosen for it on this machine (`programs`); `None` for an engine
    /// whose entry finds its own (a scripted agent of the tests).
    pub program: Option<Choice>,
    /// The session is prepared ahead of its first message (`harness_prepare`): an engine
    /// that can start what [`Engine::warm`] starts while it connects does so. Never a
    /// prompt.
    pub ahead: bool,
    /// The engine of a task's session: an engine that can keep its sessions does, so that
    /// the task goes on in it when reopened or restarted. Never a sub-agent's, whose
    /// session the task never journals nor removes.
    pub sessions: bool,
}

/// One engine of the registry: what the window shows of it, and how the host
/// connects it, lists its models and checks its account.
pub struct Entry {
    /// The engine's name in the journal (`task.created.engine`), the commands
    /// and `delegate`: never renamed, old journals and sessions name it so.
    pub id: &'static str,
    /// Display name in the engine picker.
    pub name: &'static str,
    /// Key of the logo the window draws; an unknown key gets a generic one.
    pub logo: &'static str,
    /// The account it runs on, as `harness_account` names it.
    pub provider: &'static str,
    /// Display name of the account provider.
    pub provider_name: &'static str,
    /// Several accounts, chosen per session (Claude, Codex), and how this machine keeps
    /// them; `None`: the engine runs on its single account, the default one.
    accounts: Option<AccountBook>,
    /// What its provider instances may be (`providers`, the T3 Code model).
    pub(crate) instances: InstanceSpec,
    /// The engine's own name for a permission mode. Which modes, and the fast
    /// mode, depend on the model: the catalog says it.
    pub mode_names: &'static [(PermissionMode, &'static str)],
    /// How the journal counts the tokens of its turns (« Réglages → Activité »).
    pub(crate) usage: TokenReport,
    driver: Driver,
    /// Whether the driver talks directly to a remote API instead of a local program.
    pub native: bool,
    /// On trial: the window offers it under dev mode only (ACP agents, native ACP agents).
    pub(crate) trial: bool,
    /// How its program is found on a machine (`programs`, DEV-ESC-82); `None`: its
    /// entry finds it alone (a scripted agent of the tests).
    pub(crate) program: Option<ProgramSpec>,
}

/// What drives an engine of the registry.
enum Driver {
    /// An engine crate of its own, which connects it and lists its models.
    Native {
        connect: fn(Connection<'_>) -> Result<Box<dyn Engine>, String>,
        models: fn(&EngineIdentity, &Path) -> Result<Vec<ModelInfo>, String>,
        /// Installs its pinned version in the data directory, if orcharness knows how.
        install: Option<Installer>,
    },
    /// An agent of the Agent Client Protocol, driven by `orcharness-kernel-engine-acp`.
    Acp(&'static orcharness_kernel_engine_acp::AcpAgent),
    /// A direct API provider. No CLI, runtime installation or local engine process.
    Api {
        connect: fn(Connection<'_>) -> Result<Box<dyn Engine>, String>,
        models: fn(&EngineIdentity, &Path) -> Result<Vec<ModelInfo>, String>,
    },
}

/// Installs an engine's program in the data directory; `cancelled` stops it, the
/// progress is (received, total) bytes.
pub type Installer = fn(&Path, &AtomicBool, &dyn Fn(u64, Option<u64>)) -> Result<PathBuf, String>;

impl Driver {
    fn connect(&self, at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
        match self {
            Self::Native { connect, .. } | Self::Api { connect, .. } => connect(at),
            Self::Acp(agent) => acp::connect(agent, at),
        }
    }

    fn models(&self, identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
        match self {
            Self::Native { models, .. } | Self::Api { models, .. } => models(identity, data_dir),
            Self::Acp(agent) => acp::models(agent, data_dir),
        }
    }

    fn install(
        &self,
        data_dir: &Path,
        cancelled: &AtomicBool,
        on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Option<Result<PathBuf, String>> {
        match self {
            Self::Native { install, .. } => {
                Some(install.as_ref()?(data_dir, cancelled, on_progress))
            }
            Self::Api { .. } => None,
            Self::Acp(agent) => {
                agent.setup?;
                Some(crate::install::agent(
                    agent,
                    data_dir,
                    cancelled,
                    on_progress,
                ))
            }
        }
    }
}

/// What [`AccountBook::list`] gets from the host.
pub struct Listing<'a> {
    /// Directory containing this engine's local account book.
    pub data_dir: &'a Path,
    /// A sign-in of this account runs now: its card stays, with its link.
    pub signing_in: &'a dyn Fn(&AccountId) -> bool,
}

/// What a driver's provider instances may be (`providers`): where its default
/// instance lives, whether it borrows the machine's CLI login, and how they sign in.
pub(crate) struct InstanceSpec {
    /// The default instance's home, relative to the data directory.
    pub home: &'static str,
    /// The machine's own CLI login is an instance of its own (`<driver>-cli`).
    pub borrowed_login: bool,
    /// The sign-in methods it accepts, the first one for a new instance.
    pub auth: &'static [crate::providers::AuthMethod],
    /// The environment variables an instance may set; none until a driver declares one.
    pub env: &'static [&'static str],
    /// Where its instances billed to the API may send their requests, its direct API
    /// first (`providers::endpoint`); none for a driver without API keys.
    pub endpoints: &'static [crate::providers::ApiEndpoint],
}

/// The accounts of an engine with several, one folder each in the data directory.
/// The host keeps what every engine shares: one operation at a time per account,
/// no removal while a session runs on it (`logins.rs`).
pub struct AccountBook {
    /// The accounts of this machine, in the order the window lists them.
    pub(crate) list: fn(&Listing<'_>) -> Result<Vec<EngineAccount>, String>,
    /// A new, signed-out account.
    pub(crate) create: fn(&Path, &str) -> Result<EngineAccount, String>,
    pub(crate) rename: fn(&Path, &AccountId, &str) -> Result<EngineAccount, String>,
    /// Signs the account out, then removes its folder.
    pub(crate) remove: fn(&Path, &AccountId) -> Result<(), String>,
    /// Refuses an account that is gone; nothing replaces it.
    pub(crate) require: fn(&Path, &AccountId) -> Result<(), String>,
    /// Every account folder of the machine, the default one included, without the
    /// window's filtering: what `providers` imports as instances.
    pub(crate) folders: fn(&Path) -> Result<Vec<EngineAccount>, String>,
    /// An account's folder, relative to the data directory.
    pub(crate) home: fn(&AccountId) -> String,
}

impl AccountBook {
    /// Lists accounts in the order shown by the client.
    pub fn list(&self, at: &Listing<'_>) -> Result<Vec<EngineAccount>, String> {
        (self.list)(at)
    }

    /// Creates a signed-out account with the given display name.
    pub fn create(&self, data_dir: &Path, name: &str) -> Result<EngineAccount, String> {
        (self.create)(data_dir, name)
    }

    /// Renames an account while preserving its identifier and login.
    pub fn rename(
        &self,
        data_dir: &Path,
        account: &AccountId,
        name: &str,
    ) -> Result<EngineAccount, String> {
        (self.rename)(data_dir, account, name)
    }

    /// Signs out and removes the account's data directory.
    pub fn remove(&self, data_dir: &Path, account: &AccountId) -> Result<(), String> {
        (self.remove)(data_dir, account)
    }
}

/// How an engine reports the tokens of its turns in the journal.
pub(crate) enum TokenReport {
    /// Each `kind` event counts what one turn used, at the pointer `tokens`.
    PerTurn {
        kind: &'static str,
        tokens: &'static str,
    },
    /// Each `kind` event gives the running total of a thread (the field `thread`,
    /// else the task) at `total`. Older streams only give the last increment.
    RunningTotal {
        kind: &'static str,
        thread: &'static str,
        total: &'static str,
        last: &'static str,
    },
}

impl TokenReport {
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::PerTurn { kind, .. } | Self::RunningTotal { kind, .. } => kind,
        }
    }
}

/// The entries in the order of the model picker: the engines of their own crates, then
/// one per ACP agent orcharness knows (`orcharness_kernel_engine_acp::AGENTS`).
pub static ENGINES: LazyLock<Vec<Entry>> = LazyLock::new(|| {
    let mut engines = vec![
        Entry {
            id: "codex",
            name: "Codex",
            logo: "openai",
            provider: "chatgpt",
            provider_name: "ChatGPT",
            accounts: Some(AccountBook {
                list: codex_account_list,
                create: |data_dir, name| {
                    codex_accounts::create(data_dir, name)
                        .map(codex_account)
                        .map_err(|e| e.to_string())
                },
                rename: |data_dir, account, name| {
                    codex_accounts::rename(data_dir, account.as_str(), name)
                        .map(codex_account)
                        .map_err(|e| e.to_string())
                },
                remove: |data_dir, account| {
                    let program = EngineChoice::parse("codex")?.program(data_dir);
                    let config = codex_config(data_dir, program.as_ref())?
                        .own_account(data_dir, account.as_str());
                    codex_accounts::remove(&config, data_dir, account.as_str())
                        .map_err(|e| e.to_string())
                },
                require: |data_dir, account| {
                    codex_accounts::require(data_dir, account.as_str()).map_err(|e| e.to_string())
                },
                folders: |data_dir| {
                    codex_accounts::list(data_dir)
                        .map(|list| list.into_iter().map(codex_account).collect())
                        .map_err(|e| e.to_string())
                },
                home: |account| format!("{}/{account}", codex_accounts::ACCOUNTS_DIR),
            }),
            instances: InstanceSpec {
                home: "codex-home",
                borrowed_login: true,
                auth: &[
                    crate::providers::AuthMethod::Subscription,
                    crate::providers::AuthMethod::ApiKey,
                ],
                env: &["OPENAI_API_KEY", "OPENROUTER_API_KEY"],
                endpoints: &[
                    crate::providers::endpoint::OPENAI,
                    crate::providers::endpoint::OPENROUTER_FOR_CODEX,
                ],
            },
            mode_names: &[],
            usage: TokenReport::RunningTotal {
                kind: "engine.codex.usage",
                thread: "threadId",
                total: "/tokenUsage/total",
                last: "/tokenUsage/last",
            },
            native: false,
            trial: false,
            driver: Driver::Native {
                connect: connect_codex,
                models: codex_models,
                install: Some(|data_dir, cancelled, progress| {
                    crate::install::codex(data_dir, cancelled, progress)
                }),
            },
            program: Some(ProgramSpec {
                env: "ORCHARNESS_KERNEL_CODEX",
                machine: Machine::Find(crate::programs::codex_on_machine),
                managed: Managed::At(orcharness_kernel_engine_codex::installed_program),
                validated: orcharness_kernel_engine_codex::CODEX_VERSION,
                contract: Some(&crate::compat::contracts::CODEX),
            }),
        },
        Entry {
            id: "claude",
            name: "Claude Code",
            logo: "anthropic",
            provider: "claude",
            provider_name: "Claude",
            accounts: Some(AccountBook {
                list: claude_account_list,
                create: |data_dir, name| {
                    claude_accounts::create(data_dir, name).map_err(|e| e.to_string())
                },
                rename: |data_dir, account, name| {
                    claude_accounts::rename(data_dir, account, name).map_err(|e| e.to_string())
                },
                remove: |data_dir, account| {
                    let config = ClaudeConfig::for_account(data_dir, account);
                    claude_accounts::remove(&config, data_dir).map_err(|e| e.to_string())
                },
                require: |data_dir, account| {
                    claude_accounts::require(data_dir, account).map_err(|e| e.to_string())
                },
                folders: |data_dir| claude_accounts::list(data_dir).map_err(|e| e.to_string()),
                home: |account| format!("{}/{account}", claude_accounts::ACCOUNTS_DIR),
            }),
            instances: InstanceSpec {
                home: "claude-home",
                borrowed_login: true,
                auth: &[
                    crate::providers::AuthMethod::Subscription,
                    crate::providers::AuthMethod::ApiKey,
                ],
                env: &["ANTHROPIC_API_KEY", "OPENROUTER_API_KEY"],
                endpoints: &[
                    crate::providers::endpoint::ANTHROPIC,
                    crate::providers::endpoint::OPENROUTER_FOR_CLAUDE,
                ],
            },
            mode_names: &[(PermissionMode::Full, "Bypass permissions")],
            usage: TokenReport::PerTurn {
                kind: "engine.claude.usage",
                tokens: "/total/totalTokens",
            },
            native: false,
            trial: false,
            driver: Driver::Native {
                connect: connect_claude,
                models: claude_models,
                // Claude Code installs by its own command, which the card gives.
                install: None,
            },
            // Any version runs, as T3 Code runs it: the manifest only advises.
            program: Some(ProgramSpec {
                env: "ORCHARNESS_KERNEL_CLAUDE",
                machine: Machine::Find(claude_on_machine),
                managed: Managed::None,
                validated: orcharness_kernel_engine_claude::CLAUDE_VERSION,
                contract: Some(&crate::compat::contracts::CLAUDE),
            }),
        },
    ];
    engines.push(openrouter::entry());
    engines.push(grok::entry());
    // Every ACP agent is a kernel engine. OpenCode, validated by its contract test
    // (`tests/opencode.rs`), is offered without dev mode; another one stays on trial.
    engines.extend(
        orcharness_kernel_engine_acp::AGENTS
            .iter()
            .map(|agent| Entry {
                trial: agent.id != orcharness_kernel_engine_acp::opencode::OPENCODE.id,
                ..acp::entry(agent)
            }),
    );
    // The others of this machine, installed or declared by the user: no name of theirs is here.
    // Not in this crate's tests, which count the entries.
    if cfg!(not(test)) {
        let ids: Vec<&str> = engines.iter().map(|entry| entry.id).collect();
        let found = orcharness_kernel_engine_acp::on_machine().iter();
        let found = found.filter(|agent| !ids.contains(&agent.id));
        let found: Vec<Entry> = found
            .map(|agent| Entry {
                trial: false,
                ..acp::entry(agent)
            })
            .collect();
        engines.extend(found);
    }
    // Native ACP agents: Antigravity alone, on standby, only in a build with `agy`.
    #[cfg(feature = "agy")]
    engines.extend(acp_native::entries());
    engines
});

/// Engines on standby, absent from this build, as `(id, name)`: Antigravity without the
/// feature `agy`. A task that ran on one never reopens (`HarnessConfig::standby_engines`),
/// and an instance of one is not listed.
#[cfg(not(feature = "agy"))]
pub const STANDBY: &[(&str, &str)] = &[("agy", "Antigravity")];
#[cfg(feature = "agy")]
/// Engine IDs and names intentionally unavailable in this build.
pub const STANDBY: &[(&str, &str)] = &[];

/// The OpenAI-compatible driver of the declarative instances (`providers::declarative`):
/// parsed by id like an entry, but out of [`ENGINES`], so that nothing lists, offers or
/// counts it unless `providers.declarative` is on.
pub(crate) static DECLARATIVE: LazyLock<Entry> = LazyLock::new(openrouter::compatible_entry);

/// The ids of [`ENGINES`]; `delegate` and `spawn_task` offer those of
/// [`EngineChoice::agent_engines`].
pub(crate) static ENGINE_IDS: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| ENGINES.iter().map(|entry| entry.id).collect());

/// The window's view of an entry, `harness_engines`: `modeNames` is a map.
impl Serialize for Entry {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        struct ModeNames(&'static [(PermissionMode, &'static str)]);
        impl Serialize for ModeNames {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_map(self.0.iter().map(|(mode, name)| (mode, name)))
            }
        }
        let mut view = serializer.serialize_struct("EngineDescriptor", 10)?;
        view.serialize_field("id", self.id)?;
        view.serialize_field("name", self.name)?;
        view.serialize_field("logo", self.logo)?;
        view.serialize_field("provider", self.provider)?;
        view.serialize_field("providerName", self.provider_name)?;
        view.serialize_field("accounts", &self.accounts.is_some())?;
        if matches!(self.provider, "chatgpt" | "grok") {
            use orcharness_rpc::accounts::LoginMethod::{Browser, Device};
            let methods: &[_] = if orcharness_kernel_sandbox::HOST_BUILD || self.provider == "grok"
            {
                &[Device]
            } else {
                &[Browser, Device]
            };
            view.serialize_field("loginMethods", methods)?;
        }
        view.serialize_field("modeNames", &ModeNames(self.mode_names))?;
        // An ACP agent is on trial: the window offers it under dev mode only.
        if self.native {
            view.serialize_field("native", &true)?;
        }
        view.serialize_field("trial", &self.trial)?;
        // Where a session on it acts, before one is started; a client may ignore it.
        view.serialize_field("isolation", &self.isolation())?;
        // Where its instances billed to the API may send requests, and their key's variable.
        view.serialize_field("apiEndpoints", self.instances.endpoints)?;
        // The wire flag routes the client to the API key form. A direct
        // subscription transport still uses the provider account picker.
        if matches!(self.driver, Driver::Api { .. }) && self.accounts.is_none() {
            view.serialize_field("api", &true)?;
        }
        // Its providers are connected in its own terminal (`harness_engine_login_terminal`).
        if matches!(self.driver, Driver::Acp(agent) if agent.setup.is_some()) {
            view.serialize_field("terminalLogin", &true)?;
        }
        view.end()
    }
}

/// The registry, as `harness_engines` gives it to the window.
pub fn descriptors() -> &'static [Entry] {
    &ENGINES
}

impl crate::HarnessHost {
    /// The registry as `harness_engines` gives it: each entry with its settings on this
    /// machine (declarative instances, API drivers), then the refusal of a confined
    /// loopback this machine makes.
    pub fn engine_descriptors(&self) -> Result<serde_json::Value, String> {
        let mut result = serde_json::to_value(descriptors()).map_err(|e| e.to_string())?;
        let ready = self.ready_ref()?;
        crate::providers::declarative::describe(&ready.data_dir, &mut result)?;
        crate::providers::drivers::describe(&ready.data_dir, &mut result)?;
        // Last: no setting above lifts it.
        let refusal = loopback_refusal(
            cfg!(windows),
            ready
                .flags
                .on(orcharness_kernel_core::flags::Flag::EngineSandbox),
            orcharness_kernel_sandbox::loopback_status,
        );
        mark_loopback_refusal(&mut result, refusal)?;
        Ok(result)
    }
}

/// Why an agent with a local server cannot start on this machine, read from `status`
/// (`loopback_status`), and whether turning `engine.sandbox` off would lift it. On
/// Windows nothing lifts it: an AppContainer's loopback exemption needs an administrator
/// and opens every local service. Elsewhere a failed probe (a Linux kernel whose
/// launcher cannot give a network namespace) refuses it only under `engine.sandbox`,
/// as its start does (`loopback_unsandboxable`).
pub(crate) fn loopback_refusal(
    windows: bool,
    engine_sandbox: bool,
    status: impl FnOnce() -> Result<(), &'static str>,
) -> Option<(&'static str, bool)> {
    if windows {
        status().err().map(|missing| (missing, false))
    } else if engine_sandbox {
        status().err().map(|missing| (missing, true))
    } else {
        None
    }
}

/// Marks, in the registry the window reads (`harness_engines`), each engine whose agent
/// talks to a server of its own on the loopback (`AcpAgent::loopback`, OpenCode, found
/// by id) `enabled: false` with its `unavailable` reason when [`loopback_refusal`] gives
/// one, whatever its own settings said before, and what to do when a flag lifts it.
pub(crate) fn mark_loopback_refusal(
    engines: &mut serde_json::Value,
    refusal: Option<(&str, bool)>,
) -> Result<(), String> {
    let Some((missing, lifted_by_flag)) = refusal else {
        return Ok(());
    };
    for entry in engines.as_array_mut().ok_or("engine registry unreadable")? {
        let needs_loopback = orcharness_kernel_engine_acp::AGENTS
            .iter()
            .any(|agent| agent.loopback && entry["id"] == agent.id);
        if needs_loopback {
            let name = entry["name"].as_str().unwrap_or("this agent").to_owned();
            entry["enabled"] = serde_json::Value::Bool(false);
            let mut reason = format!(
                "{name} unavailable on this machine: its local server needs a confined loopback, \
                 refused here ({missing})"
            );
            if lifted_by_flag {
                reason.push_str(
                    ". To use it here, turn off the flag engine.sandbox (Settings → Sandbox \
                     says how): the kernel stays isolated",
                );
            }
            entry["unavailable"] = serde_json::Value::String(reason);
        }
    }
    Ok(())
}

/// An engine of the registry.
#[derive(Clone, Copy)]
pub struct EngineChoice(&'static Entry);

impl EngineChoice {
    /// Resolves an exact registry ID, with an error naming available engines.
    pub fn parse(name: &str) -> Result<Self, String> {
        ENGINES
            .iter()
            .find(|entry| entry.id == name)
            .map(Self)
            .ok_or_else(|| {
                format!(
                    "engine {name} is not plugged into the harness ({})",
                    ENGINE_IDS.join(" or ")
                )
            })
    }

    /// Stable ID used in commands, task identity and journal entries.
    pub fn id(self) -> &'static str {
        self.0.id
    }

    /// Human-readable name of the engine.
    pub fn name(self) -> &'static str {
        self.0.name
    }

    /// Whether this engine executes its own tools outside the Kernel.
    pub fn is_native(self) -> bool {
        self.0.native
    }

    /// Whether the registry entry is driven by an API provider.
    pub fn is_api(self) -> bool {
        matches!(self.0.driver, Driver::Api { .. })
    }

    /// Registry entry used to launch this choice's runtime.
    pub fn runtime(self) -> Self {
        self
    }

    /// Whether an ID can run on the same runtime as this choice.
    pub fn uses_runtime(self, engine: &str) -> bool {
        self.id() == engine
            || Self::parse(engine).is_ok_and(|other| other.runtime() == self.runtime())
    }

    /// Selects the local program with the compatibility policy, when the driver has one.
    pub fn program(self, data_dir: &Path) -> Option<Choice> {
        let runtime = self.runtime();
        let spec = runtime.0.program.as_ref()?;
        Some(programs::choose(
            runtime.0.id,
            runtime.0.name,
            spec,
            data_dir,
        ))
    }

    pub(crate) fn program_reading(
        self,
        data_dir: &Path,
        read: impl Fn(&Path) -> Result<Option<String>, String>,
    ) -> Option<Choice> {
        let runtime = self.runtime();
        let spec = runtime.0.program.as_ref()?;
        Some(programs::choose_reading(
            runtime.id(),
            runtime.name(),
            spec,
            data_dir,
            read,
        ))
    }

    /// orcharness installs a copy of its validated version (Codex, an ACP agent's release).
    pub fn has_managed_program(self) -> bool {
        self.runtime()
            .0
            .program
            .as_ref()
            .is_some_and(|spec| !matches!(spec.managed, Managed::None))
    }

    /// The version of orcharness's copy (its validated one), `installed` or not on this
    /// machine; `None` for an engine orcharness installs no copy of (Claude Code).
    pub fn managed_copy(self, data_dir: &Path) -> Option<(&'static str, bool)> {
        let spec = self.runtime().0.program.as_ref()?;
        let path = spec.managed_program(data_dir)?;
        Some((spec.validated, path.is_file()))
    }

    /// [`Self::program`], chosen again after reading the login shell's PATH anew when
    /// none was found: one installed since (« Vérifier à nouveau ») counts.
    pub fn program_rechecked(self, data_dir: &Path) -> Option<Choice> {
        let choice = self.program(data_dir)?;
        if choice.source != programs::Source::Missing {
            return Some(choice);
        }
        orcharness_kernel_platform::shell_path::refresh_login_path();
        self.program(data_dir)
    }

    /// The account it runs on, as `harness_account` and the sign-ins name it.
    pub fn provider(self) -> &'static str {
        self.0.provider
    }

    /// Several accounts, chosen per session: the task names one, the journal
    /// keeps it. The others run on their single one, the default.
    pub fn has_accounts(self) -> bool {
        self.0.accounts.is_some()
    }

    /// Refuses an account that is gone; an engine without accounts has its one.
    pub fn require_account(self, data_dir: &Path, account: &AccountId) -> Result<(), String> {
        match &self.0.accounts {
            Some(book) => (book.require)(data_dir, account),
            None => Ok(()),
        }
    }

    /// The engine whose account is `provider`, as `harness_account` names it.
    pub fn of_provider(provider: &str) -> Option<Self> {
        ENGINES
            .iter()
            .find(|entry| entry.provider == provider)
            .map(Self)
    }

    /// [`Self::parse`], plus the declarative driver while `providers.declarative` is on
    /// on this machine (read now): off, the name is refused exactly as before it existed.
    pub(crate) fn parse_on(name: &str, data_dir: &Path) -> Result<Self, String> {
        if name == DECLARATIVE.id && crate::providers::declarative::flag_on(data_dir).is_ok() {
            return Ok(Self(&DECLARATIVE));
        }
        Self::parse(name)
    }

    /// [`Self::of_provider`], plus the declarative driver while its flag is on.
    pub(crate) fn of_provider_on(provider: &str, data_dir: &Path) -> Option<Self> {
        if provider == DECLARATIVE.provider
            && crate::providers::declarative::flag_on(data_dir).is_ok()
        {
            return Some(Self(&DECLARATIVE));
        }
        Self::of_provider(provider)
    }

    /// The ACP agent it is, when its entry says how orcharness sets it up (OpenCode):
    /// install, connections of its providers. Refused for any other engine.
    pub fn agent_setup(self) -> Result<&'static orcharness_kernel_engine_acp::AcpAgent, String> {
        match self.0.driver {
            Driver::Acp(agent) if agent.setup.is_some() => Ok(agent),
            _ => Err(format!(
                "{} is not set up this way from orcharness",
                self.0.name
            )),
        }
    }

    /// Installs its pinned version in the data directory; refused for an engine orcharness
    /// does not install (Claude Code).
    pub fn install(
        self,
        data_dir: &Path,
        cancelled: &AtomicBool,
        on_progress: &dyn Fn(u64, Option<u64>),
    ) -> Result<PathBuf, String> {
        self.0
            .driver
            .install(data_dir, cancelled, on_progress)
            .unwrap_or_else(|| Err(format!("{} is not installed from orcharness", self.0.name)))
    }

    /// What its provider instances may be.
    pub(crate) fn instances(self) -> &'static InstanceSpec {
        &self.0.instances
    }

    /// Why the login of its machine's CLI starts nothing here, for an engine that borrows it.
    pub(crate) fn borrowed_refusal(self, data_dir: &Path) -> Option<&'static str> {
        match self.provider() {
            "claude" => claude_cli_refusal(data_dir),
            "chatgpt" => codex_cli_refusal(data_dir),
            "grok" => grok_cli_refusal(data_dir),
            _ => None,
        }
    }

    /// The OpenAI-compatible driver of the declarative instances, out of [`Self::all`].
    pub(crate) fn declarative() -> Self {
        Self(&DECLARATIVE)
    }

    /// Every engine of the registry, in its order.
    pub fn all() -> impl Iterator<Item = Self> {
        ENGINES.iter().map(Self)
    }

    /// How it keeps its accounts; refused for an engine that runs on a single one.
    pub fn accounts(self) -> Result<&'static AccountBook, String> {
        self.0
            .accounts
            .as_ref()
            .ok_or_else(|| format!("{} has only one account", self.0.name))
    }
}

impl PartialEq for EngineChoice {
    fn eq(&self, other: &Self) -> bool {
        self.0.id == other.0.id
    }
}

impl Eq for EngineChoice {}

impl fmt::Debug for EngineChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0.id)
    }
}

/// Connects the engine (its account is checked there) and points it at the worktree.
/// `account`: the engine's account, refused if it is gone, never replaced by another;
/// an engine without accounts has one. `notes` go to the engine's instructions (the
/// recap of a reopened task), after `rules`, the project rules orcharness read for the
/// task. `delegates`: it also gets `delegate`, which a sub-agent never does. `workers`:
/// it also gets `spawn_task`, `wait` and `result`, which a worker never does. `mcp`: the
/// task has MCP servers, which its kernel reaches by `tools`; `mcp_tools`: the native tools
/// of those with `codemode: false` ([`orcharness_kernel_core::harness::Harness::native_mcp_tools`]).
/// `program`: the one [`EngineChoice::program`] chose and the session journaled; `None`
/// chooses it here (a sub-agent).
// One argument per thing a session decides.
#[allow(clippy::too_many_arguments)]
pub fn connect(
    choice: EngineChoice,
    identity: &EngineIdentity,
    data_dir: &Path,
    flags: &Flags,
    worktree: &Path,
    notes: Option<String>,
    rules: Option<String>,
    delegates: bool,
    workers: bool,
    mcp: bool,
    mcp_tools: Vec<orcharness_kernel_core::engine::ToolSpec>,
    program: Option<Choice>,
) -> Result<Box<dyn Engine>, String> {
    connect_ahead(
        choice, identity, data_dir, flags, worktree, notes, rules, delegates, workers, mcp, false,
        mcp_tools, program, false, false, false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn connect_ahead(
    choice: EngineChoice,
    identity: &EngineIdentity,
    data_dir: &Path,
    flags: &Flags,
    worktree: &Path,
    notes: Option<String>,
    rules: Option<String>,
    delegates: bool,
    workers: bool,
    mcp: bool,
    host_command: bool,
    mcp_tools: Vec<orcharness_kernel_core::engine::ToolSpec>,
    program: Option<Choice>,
    ahead: bool,
    sessions: bool,
    native_search: bool,
) -> Result<Box<dyn Engine>, String> {
    orcharness_kernel_sandbox::require().map_err(|e| e.to_string())?;
    let capabilities = Capabilities {
        agents: delegates,
        workers,
        mcp,
        host_command,
        native_search,
        mcp_tools: mcp_tools.into(),
        // A kernel-isolated session is never offered a native engine.
        agent_engines: choice.ready_engines(data_dir),
        ..Capabilities::from_flags(flags)
    };
    let sandbox = engine_sandbox(data_dir, flags, Some(worktree)).map_err(|e| e.to_string())?;
    let program = program.or_else(|| choice.program(data_dir));
    choice.0.driver.connect(Connection {
        flags,
        identity,
        data_dir,
        capabilities,
        sandbox,
        worktree,
        notes,
        rules,
        program,
        ahead,
        sessions,
    })
}

/// Codex as the app runs it: the program chosen on this machine, at its version only;
/// refused when none runs here. Without the CLI's login, which a session adds.
pub(crate) fn codex_config(
    data_dir: &Path,
    program: Option<&Choice>,
) -> Result<CodexConfig, String> {
    let mut config = CodexConfig::isolated(data_dir);
    if let Some(program) = program {
        let (path, accepted) = program.require()?;
        config.program = vec![path.into_os_string()];
        config.accepted_versions = accepted;
    }
    Ok(config)
}

/// Claude Code's program, found as its crate finds it: the machine's current one
/// (`~/.local/bin`, then the PATH without shell wrappers), whatever its version.
fn claude_on_machine() -> Vec<PathBuf> {
    let found = PathBuf::from(orcharness_kernel_engine_claude::default_program());
    if found.is_absolute() && found.is_file() {
        vec![found]
    } else {
        Vec::new()
    }
}

/// Codex on one of its accounts, refused when it is gone (never another instead).
pub(crate) fn codex_account_config(
    data_dir: &Path,
    account: &AccountId,
    program: Option<&Choice>,
) -> Result<CodexConfig, String> {
    codex_accounts::require(data_dir, account.as_str()).map_err(|e| e.to_string())?;
    Ok(codex_config(data_dir, program)?.on_account(data_dir, account.as_str()))
}

/// Codex as `identity` runs it: an instance's own home with its key, never the CLI's
/// login there; else one of its accounts.
pub(crate) fn codex_identity_config(
    data_dir: &Path,
    identity: &EngineIdentity,
    program: Option<&Choice>,
) -> Result<CodexConfig, String> {
    let mut config = match &identity.home {
        Some(home) => {
            let mut config = codex_config(data_dir, program)?;
            config.codex_home = home.clone();
            config.cli_home = None;
            config
        }
        None => codex_account_config(data_dir, &identity.account, program)?,
    };
    config.secret_env = identity.secret_env.clone();
    if identity.endpoint == Some(crate::providers::Endpoint::Openrouter) {
        config.gateway = Some(orcharness_kernel_engine_codex::Gateway::OpenRouter);
    }
    Ok(config)
}

/// Claude Code as `identity` runs it: an instance's own home (`CLAUDE_CONFIG_DIR`) with
/// its key, else one of its accounts, refused when gone.
pub(crate) fn claude_identity_config(
    data_dir: &Path,
    identity: &EngineIdentity,
) -> Result<ClaudeConfig, String> {
    let mut config = match &identity.home {
        Some(home) => ClaudeConfig {
            config_dir: home.clone(),
            work_dir: home.clone(),
            cli_fallback: None,
            ..ClaudeConfig::isolated(data_dir)
        },
        None => {
            claude_accounts::require(data_dir, &identity.account).map_err(|e| e.to_string())?;
            let mut config = ClaudeConfig::for_account(data_dir, &identity.account);
            if !identity.cli_fallback {
                config.cli_fallback = None;
            }
            config
        }
    };
    config.secret_env = identity.secret_env.clone();
    if identity.endpoint == Some(crate::providers::Endpoint::Openrouter) {
        config.gateway = Some(orcharness_kernel_engine_claude::Gateway::OpenRouter);
    }
    Ok(config)
}

fn connect_codex(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let mut config = codex_identity_config(at.data_dir, at.identity, at.program.as_ref())?;
    config.mode = CodexMode::Orcharness;
    config.capabilities = at.capabilities.clone();
    config.sandbox = at.sandbox;
    config.extra_instructions = at.notes;
    config.rules = at.rules;
    let mut engine = CodexEngine::connect(config, TURN_TIMEOUT).map_err(|e| e.to_string())?;
    engine.set_cwd(at.worktree.to_path_buf());
    Ok(Box::new(engine))
}

pub(crate) fn connect_without_tools(
    choice: EngineChoice,
    identity: &EngineIdentity,
    data_dir: &Path,
    worktree: &Path,
    instructions: &str,
    model: &orcharness_kernel_core::engine::ModelChoice,
    deadline: &orcharness_kernel_core::harness::AgentDeadline,
) -> Result<Box<dyn Engine>, String> {
    let program = choice.program(data_dir);
    let mut engine: Box<dyn Engine> = match choice.id() {
        "codex" => {
            let config = codex_identity_config(data_dir, identity, program.as_ref())?;
            Box::new(
                CodexEngine::connect_without_tools(
                    config,
                    worktree,
                    data_dir,
                    instructions,
                    deadline,
                )
                .map_err(|error| error.to_string())?,
            )
        }
        "claude" => {
            let mut config = claude_identity_config(data_dir, identity)?;
            if let Some(chosen) = program.and_then(|program| program.chosen) {
                config.program = vec![chosen.path.into_os_string()];
            }
            Box::new(
                ClaudeEngine::connect_without_tools(
                    config,
                    worktree,
                    data_dir,
                    instructions,
                    deadline,
                )
                .map_err(|error| error.to_string())?,
            )
        }
        _ => {
            return Err(format!(
                "{} does not support requests without tools",
                choice.name()
            ))
        }
    };
    engine.set_model(model).map_err(|error| error.to_string())?;
    Ok(engine)
}

/// Lifetime of Claude Code's prompt-cache writes on this machine, as the CLI's
/// `--claude-cache-ttl` sets it: `5m` or `1h`. Unset, the SDK bridge starts at five minutes
/// and goes to one hour after a longer pause (`claude-sdk/src/cache.ts`); without the bridge,
/// Claude Code keeps its own choice (one hour on a subscription). One hour pays a write twice the input price instead of 1.25
/// times, and keeps the cache across a pause of up to an hour (a card left waiting).
pub const CLAUDE_CACHE_TTL_ENV: &str = "ORCHARNESS_KERNEL_CLAUDE_CACHE_TTL";

/// Whether Claude's sessions read orcharness's short instructions (`claude.short_prompt`).
pub(crate) fn short_prompt(flags: &Flags) -> bool {
    flags.on(orcharness_kernel_core::flags::Flag::ClaudeShortPrompt)
}

/// The Claude Code configuration of a session, before its engine connects.
fn claude_config(at: &Connection<'_>) -> Result<ClaudeConfig, String> {
    let mut config = claude_identity_config(at.data_dir, at.identity)?;
    config.prompt_cache_ttl = match std::env::var(CLAUDE_CACHE_TTL_ENV) {
        Ok(value) if !value.is_empty() => Some(
            orcharness_kernel_engine_claude::CacheTtl::parse(&value)
                .map_err(|error| format!("{CLAUDE_CACHE_TTL_ENV}: {error}"))?,
        ),
        _ => None,
    };
    config.refusal_fallback = at
        .flags
        .on(orcharness_kernel_core::flags::Flag::ClaudeRefusalFallback);
    if at.flags.on(orcharness_kernel_core::flags::Flag::ClaudeSdk) {
        config.sdk_bridge = Some(
            orcharness_kernel_engine_claude::sdk::program(at.data_dir)
                .map_err(|e| e.to_string())?,
        );
        config.configure_auto_classifier(at.flags, Confinement::current());
    }
    // The one journaled; any version runs, Claude Code's `system/init` says which.
    if let Some(chosen) = at.program.as_ref().and_then(|p| p.chosen.as_ref()) {
        config.program = vec![chosen.path.clone().into_os_string()];
    }
    config.mode = ClaudeMode::Orcharness;
    // A task's sessions are kept, so that it goes on in its own when reopened or restarted:
    // in orcharness's folder of the account (`CLAUDE_CONFIG_DIR`), removed with the task.
    // Never in the machine's `~/.claude`, the CLI login's own folder, but for a task that took
    // in a conversation of that login (`docs/agents/native-import.md`).
    config.persist_session = at.sessions;
    config.capabilities = at.capabilities.clone();
    // A session of the user's: a sub-agent keeps the full instructions.
    config.capabilities.short = at.sessions && short_prompt(at.flags);
    config.sandbox = at.sandbox.clone();
    config.extra_instructions = at.notes.clone();
    config.rules = at.rules.clone();
    Ok(config)
}

fn connect_claude(at: Connection<'_>) -> Result<Box<dyn Engine>, String> {
    let config = claude_config(&at)?;
    let worktree = at.worktree.to_path_buf();
    // Prepared ahead: Claude Code starts while its sign-in is checked, not after.
    let engine = if at.ahead {
        ClaudeEngine::connect_started(config, TURN_TIMEOUT, worktree)
    } else {
        ClaudeEngine::connect(config, TURN_TIMEOUT).map(|mut engine| {
            engine.set_cwd(worktree);
            engine
        })
    };
    Ok(Box::new(engine.map_err(|e| e.to_string())?))
}

/// Search for an ACP task borrows the first available native login. Connecting
/// only checks availability; each query is sent once, after selecting an engine.
pub(crate) fn web_search_fallback(
    data_dir: &Path,
    worktree: &Path,
    deadline: &orcharness_kernel_core::harness::AgentDeadline,
    borrowable: &orcharness_kernel_core::harness::Borrowable<'_>,
) -> Result<Box<dyn Engine>, orcharness_kernel_core::engine::EngineError> {
    use orcharness_kernel_core::engine::EngineError;
    use orcharness_kernel_core::org_policy::Connection;

    let claude = EngineChoice::parse("claude").expect("registered Claude");
    let codex = EngineChoice::parse("codex").expect("registered Codex");
    let mut reasons = Vec::new();

    let claude_program = claude.program(data_dir).expect("Claude program spec");
    let allowed = |id| borrowable(id, Connection::Account);
    match allowed("claude").and_then(|()| claude_program.require()) {
        Ok((path, _)) => {
            let accounts = claude_accounts::list(data_dir).unwrap_or_else(|error| {
                reasons.push(format!("Claude accounts: {error}"));
                Vec::new()
            });
            let ids = std::iter::once(AccountId::cli()).chain(
                accounts
                    .into_iter()
                    .filter_map(|account| AccountId::parse(&account.id).ok()),
            );
            let mut reason = "no account signed in".to_owned();
            for id in ids {
                deadline.remaining().map_err(EngineError)?;
                let mut config = ClaudeConfig::for_account(data_dir, &id);
                config.program = vec![path.clone().into_os_string()];
                match ClaudeEngine::connect_web_search(config, worktree, data_dir, deadline) {
                    Ok(engine) => match borrowable("claude", engine.connection()) {
                        Ok(()) => return Ok(Box::new(engine)),
                        Err(refused) => reason = refused,
                    },
                    Err(error) => reason = error.to_string(),
                }
            }
            reasons.push(format!("Claude: {reason}"));
        }
        Err(reason) => reasons.push(format!("Claude: {reason}")),
    }

    let codex_program = codex.program(data_dir).expect("Codex program spec");
    match allowed("codex").and_then(|()| codex_config(data_dir, Some(&codex_program))) {
        Ok(config) => {
            let accounts = codex_accounts::list(data_dir).unwrap_or_else(|error| {
                reasons.push(format!("Codex accounts: {error}"));
                Vec::new()
            });
            let mut reason = "no account signed in".to_owned();
            for account in codex_accounts::cli_account().into_iter().chain(accounts) {
                deadline.remaining().map_err(EngineError)?;
                let config = config.clone().on_account(data_dir, &account.id);
                match CodexEngine::connect_web_search(config, worktree, data_dir, deadline) {
                    Ok(engine) if engine.account.kind.is_some() => {
                        match borrowable("codex", engine.connection()) {
                            Ok(()) => return Ok(Box::new(engine)),
                            Err(refused) => reason = refused,
                        }
                    }
                    Ok(_) => {}
                    Err(error) => reason = error.to_string(),
                }
            }
            reasons.push(format!("Codex: {reason}"));
        }
        Err(reason) => reasons.push(format!("Codex: {reason}")),
    }
    Err(EngineError(reasons.join(" | ")))
}

/// Sub-agents of a task: the same engines, logins and binaries as the task. A
/// sub-agent on the task's engine runs on the task's account, on another engine
/// on that engine's default account.
pub struct Agents {
    /// Data directory containing the task's engine programs and provider accounts.
    pub data_dir: PathBuf,
    /// Flags copied from the owning task and used when a sub-agent starts.
    pub flags: Flags,
    /// The task's identity on its own engine (its account, or its instance's home and key).
    pub identity: EngineIdentity,
    /// The task's engine: a declared agent without one runs on it.
    pub engine: EngineChoice,
    /// The catalogs read for the declared agents, kept for the session: reading one
    /// starts Codex or Claude Code. A failure is not kept, so an engine installed or
    /// signed in since counts at the next message.
    pub catalogs: Mutex<HashMap<&'static str, Vec<ModelInfo>>>,
}

impl Agents {
    /// Creates a sub-agent source for a task with an initially empty model catalog cache.
    pub fn new(
        data_dir: PathBuf,
        flags: Flags,
        identity: EngineIdentity,
        engine: EngineChoice,
    ) -> Self {
        Self {
            data_dir,
            flags,
            identity,
            engine,
            catalogs: Mutex::default(),
        }
    }

    /// The identity a sub-agent on `choice` runs on: the task's own on its engine, the
    /// default instance of any other (never the task's key on another provider),
    /// refused when that instance is disabled or not ready, as for a worker. An
    /// instance with its own home or secrets is refused too: the task could not
    /// mask values it never read.
    fn identity_for(&self, choice: EngineChoice) -> Result<EngineIdentity, String> {
        if choice == self.engine {
            return Ok(self.identity.clone());
        }
        let bound = crate::providers::bind_default(&self.data_dir, choice)?;
        if !bound.entry.enabled {
            return Err(format!("instance {} disabled", bound.id));
        }
        if bound.home.is_some() || !bound.entry.environment.is_empty() {
            return Err(format!(
                "instance {}: a subagent only runs on an account, without an API key",
                bound.id
            ));
        }
        // Its main instance: its default account may run on the CLI's login.
        Ok(EngineIdentity {
            cli_fallback: bound.cli_fallback,
            ..EngineIdentity::account(bound.account)
        })
    }
}

impl AgentSource for Agents {
    fn home_engine(&self) -> &str {
        self.engine.id()
    }

    fn engines(&self) -> Vec<String> {
        let offered = self.engine.ready_engines(&self.data_dir);
        offered.iter().map(|id| (*id).to_owned()).collect()
    }

    fn withheld(&self) -> Vec<String> {
        self.engine.withheld_engines()
    }

    fn connection(&self, engine: &str) -> Option<orcharness_kernel_core::org_policy::Connection> {
        let choice = EngineChoice::parse_on(engine, &self.data_dir).ok()?;
        Some(self.identity_for(choice).ok()?.connection())
    }

    fn models(&self, engine: &str) -> Result<Vec<ModelInfo>, String> {
        let choice = EngineChoice::parse_on(engine, &self.data_dir)?;
        let mut catalogs = self.catalogs.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(models) = catalogs.get(choice.id()) {
            return Ok(models.clone());
        }
        let models = models(choice, &self.identity_for(choice)?, &self.data_dir)?;
        catalogs.insert(choice.id(), models.clone());
        Ok(models)
    }

    fn connect(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.open(engine, worktree, notes, rules, false)
    }

    fn connect_searching(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        self.open(engine, worktree, notes, rules, true)
    }
}

impl Agents {
    /// `search`: the engine keeps its provider's web search.
    fn open(
        &self,
        engine: &str,
        worktree: &Path,
        notes: &str,
        rules: Option<&str>,
        search: bool,
    ) -> Result<Box<dyn Engine>, String> {
        let choice = EngineChoice::parse_on(engine, &self.data_dir)?;
        // `delegate` refuses it first, saying why; never started all the same.
        if !self.engine.agent_engines().contains(&choice.id()) {
            return Err(format!(
                "engine {} refused: its tools act outside the isolated kernel of this session",
                choice.name()
            ));
        }
        let notes = Some(if choice.is_native() {
            notes.replace(orcharness_kernel_core::engine::AGENT_NOTE,
                "You are a read-only sub-agent. Another agent assigned this task and reads your report. Use native read-only tools, never edit files, run commands that modify state, or request additional permissions.")
                .replace("except that your kernel stays read-only", "except that your tools stay read-only")
                // It has no `run_code`, so none of its helpers.
                .replace(orcharness_kernel_core::engine::AGENT_WEB_NOTE, "")
        } else {
            notes.to_owned()
        });
        let identity = self.identity_for(choice)?;
        // A sub-agent's kernel has no `orcharness.service`: its instructions say none.
        let flags = self
            .flags
            .without(orcharness_kernel_core::flags::Flag::SecretsBroker);
        connect_ahead(
            choice,
            &identity,
            &self.data_dir,
            &flags,
            worktree,
            notes,
            rules.map(str::to_owned),
            false,
            false,
            // A sub-agent has no MCP hub: `tools` belongs to the task's kernel.
            false,
            false,
            Vec::new(),
            None,
            false,
            false,
            search,
        )
    }
}

/// The catalog of an engine. Nothing is sent to a model: Codex lists it, Claude
/// Code answers it to `initialize`, with the accounts of `connect` (two Claude
/// subscriptions may not offer the same models), an ACP agent declares it in its session.
pub fn models(
    choice: EngineChoice,
    identity: &EngineIdentity,
    data_dir: &Path,
) -> Result<Vec<ModelInfo>, String> {
    choice.0.driver.models(identity, data_dir)
}

fn codex_models(identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    let program = EngineChoice::parse("codex")?.program(data_dir);
    codex_identity_config(data_dir, identity, program.as_ref())?
        .models()
        .map_err(|e| e.to_string())
}

fn codex_account(account: codex_accounts::Account) -> EngineAccount {
    EngineAccount {
        id: account.id,
        label: account.label,
        created_at_ms: account.created_at_ms,
        error: account.error,
        borrowed: account.borrowed,
    }
}

/// The ChatGPT accounts of this machine: the CLI's login first when its `auth.json`
/// holds one, then orcharness's default account (`codex-home`), then the others. The
/// default one always stays: it is also where it falls back on the CLI's login.
fn codex_account_list(at: &Listing<'_>) -> Result<Vec<EngineAccount>, String> {
    let mut list: Vec<EngineAccount> = codex_accounts::list(at.data_dir)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(codex_account)
        .collect();
    if let Some(mut cli) = codex_accounts::cli_account() {
        cli.error = codex_cli_refusal(at.data_dir).map(str::to_owned);
        list.insert(0, codex_account(cli));
    }
    Ok(list)
}

/// Whether the engines of this machine start in their sandbox. Flags that cannot be read
/// leave it on.
fn engines_sandboxed(data_dir: &Path) -> bool {
    let env = std::env::var(orcharness_kernel_core::flags::FLAGS_ENV).ok();
    orcharness_kernel_core::flags::Flags::load(data_dir, env.as_deref(), &[])
        .map_or(true, |flags| {
            orcharness_kernel_core::engine::engine_sandboxed(&flags)
        })
}

/// Why no session starts on the login of the machine's own Claude Code: the engine sandbox
/// is on, and cannot hold it on this system.
fn claude_cli_refusal(data_dir: &Path) -> Option<&'static str> {
    (claude_accounts::CLI_UNCONFINABLE && engines_sandboxed(data_dir))
        .then_some(claude_accounts::CLI_UNCONFINABLE_REASON)
}

/// The same for the login of the machine's own Codex.
fn codex_cli_refusal(data_dir: &Path) -> Option<&'static str> {
    orcharness_kernel_engine_codex::cli_unconfinable(engines_sandboxed(data_dir))
        .then_some(orcharness_kernel_engine_codex::CLI_UNCONFINABLE_REASON)
}

/// The same for the login of the machine's own Grok.
pub(crate) fn grok_cli_refusal(data_dir: &Path) -> Option<&'static str> {
    use orcharness_kernel_engine_acp::grok;
    grok::cli_unconfinable(engines_sandboxed(data_dir)).then_some(grok::CLI_UNCONFINABLE_REASON)
}

/// The Claude accounts of this machine: the CLI's login first when Claude Code is
/// signed in without orcharness, then orcharness's default account, then the others. A
/// signed-out default account is left out beside a usable one (`shown`).
fn claude_account_list(at: &Listing<'_>) -> Result<Vec<EngineAccount>, String> {
    let mut list = claude_accounts::list(at.data_dir).map_err(|e| e.to_string())?;
    // `claude auth status` runs Claude Code: not without the sandbox.
    if orcharness_kernel_sandbox::require().is_err() {
        return Ok(list);
    }
    if let Some(mut cli) = claude_accounts::cli_account(at.data_dir) {
        cli.error = claude_cli_refusal(at.data_dir).map(str::to_owned);
        list.insert(0, cli);
    }
    let default = AccountId::default();
    let signed_in = if (at.signing_in)(&default) {
        None
    } else {
        let config = ClaudeConfig::for_account(at.data_dir, &default);
        claude_auth::status(&config).ok().map(|s| s.logged_in)
    };
    Ok(claude_accounts::shown(list, signed_in))
}

fn claude_models(identity: &EngineIdentity, data_dir: &Path) -> Result<Vec<ModelInfo>, String> {
    let mut config = claude_identity_config(data_dir, identity)?;
    config.mode = ClaudeMode::Orcharness;
    orcharness_kernel_engine_claude::engine::models(config, data_dir).map_err(|e| e.to_string())
}

/// A real install entry point with a deterministic, offline installer.
#[cfg(all(test, not(windows), not(feature = "server")))]
pub(crate) fn reset_installer(install: Installer) -> EngineChoice {
    let mut entry = acp::entry(&orcharness_kernel_engine_acp::AGENTS[0]);
    entry.id = "reset-installer";
    entry.driver = Driver::Native {
        connect: |_| unreachable!("install fixture cannot run turns"),
        models: |_, _| unreachable!("install fixture has no catalog"),
        install: Some(install),
    };
    EngineChoice(Box::leak(Box::new(entry)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Where the sandbox cannot confine a loopback, OpenCode is listed off with its reason
    /// whatever its settings say: on Windows for good, on Linux (a probe that failed) while
    /// `engine.sandbox` is on, with what lifts it. The other engines are left as they are,
    /// and nothing changes where the loopback is confined or the flag is off.
    #[test]
    fn an_agent_with_a_local_server_is_unavailable_where_its_loopback_is_refused() {
        let listed = || {
            json!([
                { "id": "opencode", "name": "OpenCode", "enabled": true },
                { "id": "codex", "name": "Codex", "enabled": true },
            ])
        };
        let refused = |reason: &'static str| move || -> Result<(), &'static str> { Err(reason) };
        let never = || -> Result<(), &'static str> { panic!("not probed") };
        let marked = |refusal| {
            let mut engines = listed();
            mark_loopback_refusal(&mut engines, refusal).unwrap();
            assert_eq!(engines[1], listed()[1]);
            engines[0].clone()
        };
        // Windows: nothing lifts it, whatever the flag.
        for sandbox in [true, false] {
            let windows = marked(loopback_refusal(true, sandbox, refused("Windows: refused")));
            assert_eq!(windows["enabled"], false);
            let reason = windows["unavailable"].as_str().unwrap();
            assert!(reason.starts_with("OpenCode unavailable") && reason.contains("Windows"));
            assert!(!reason.contains("engine.sandbox"), "{reason}");
        }
        // Linux, the probe forced to fail: off under the sandbox, saying what lifts it.
        let linux = marked(loopback_refusal(
            false,
            true,
            refused("network namespace refused"),
        ));
        assert_eq!(linux["enabled"], false);
        let reason = linux["unavailable"].as_str().unwrap();
        assert!(
            reason.contains("network namespace refused")
                && reason.contains("turn off the flag engine.sandbox"),
            "{reason}"
        );
        // Without the sandbox it starts unconfined: not probed, left as it was.
        assert_eq!(loopback_refusal(false, false, never), None);
        assert_eq!(
            marked(loopback_refusal(false, true, || Ok(()))),
            listed()[0]
        );
    }

    #[test]
    fn only_the_engines_of_the_registry_are_accepted() {
        assert_eq!(EngineChoice::parse("codex").unwrap().id(), "codex");
        assert_eq!(EngineChoice::parse("claude").unwrap().id(), "claude");
        assert_eq!(EngineChoice::parse("grok").unwrap().id(), "grok");
        let refused = EngineChoice::parse("api").unwrap_err();
        let known = match cfg!(feature = "agy") {
            true => "codex or claude or openrouter or grok or opencode or agy",
            false => "codex or claude or openrouter or grok or opencode",
        };
        assert_eq!(
            refused,
            format!("engine api is not plugged into the harness ({known})")
        );
        assert!(EngineChoice::parse("").is_err());
    }

    /// The host sets the lifetime of Claude Code's cache writes from
    /// `ORCHARNESS_KERNEL_CLAUDE_CACHE_TTL`, as the CLI does from `--claude-cache-ttl`; unset,
    /// Claude Code keeps its own; a wrong value is refused in French.
    #[test]
    fn the_claude_cache_ttl_of_the_machine_reaches_claude_code() {
        let dir = tempfile::tempdir().unwrap();
        let identity = EngineIdentity {
            home: Some(dir.path().join("home")),
            ..EngineIdentity::default()
        };
        // `claude -p`: the SDK bridge is not built for unit tests.
        let flags = Flags::load(dir.path(), None, &["claude.sdk=off".to_owned()]).unwrap();
        let at = Connection {
            flags: &flags,
            identity: &identity,
            data_dir: dir.path(),
            capabilities: Capabilities::default(),
            sandbox: None,
            worktree: dir.path(),
            notes: None,
            rules: None,
            program: None,
            ahead: false,
            sessions: false,
        };
        let ttl = |at: &Connection<'_>| {
            let mut config = claude_config(at)?;
            config.program = vec!["claude".into()];
            let command = config
                .agent_command(dir.path(), Duration::from_secs(1))
                .unwrap();
            Ok::<_, String>(
                command
                    .get_envs()
                    .find(|(key, _)| *key == "CLAUDE_CODE_PROMPT_CACHE_TTL")
                    .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned())),
            )
        };
        std::env::remove_var(CLAUDE_CACHE_TTL_ENV);
        assert_eq!(ttl(&at).unwrap(), None);
        std::env::set_var(CLAUDE_CACHE_TTL_ENV, "1h");
        assert_eq!(ttl(&at).unwrap().as_deref(), Some("1h"));
        std::env::set_var(CLAUDE_CACHE_TTL_ENV, "2h");
        let refused = ttl(&at).unwrap_err();
        assert!(refused.contains("unknown cache duration"), "{refused}");
        std::env::remove_var(CLAUDE_CACHE_TTL_ENV);
    }

    #[test]
    fn codex_and_claude_have_accounts() {
        let codex = EngineChoice::parse("codex").unwrap();
        assert!(codex.has_accounts() && codex.accounts().is_ok());
        let claude = EngineChoice::parse("claude").unwrap();
        assert!(claude.has_accounts() && claude.accounts().is_ok());
        let opencode = EngineChoice::parse("opencode").unwrap();
        assert_eq!(
            opencode.accounts().err().unwrap(),
            "OpenCode has only one account"
        );
        assert_eq!((codex.provider(), claude.provider()), ("chatgpt", "claude"));
    }

    /// A sub-agent on another engine goes through that engine's default instance,
    /// as a worker does: disabled, it is refused rather than used anyway.
    #[test]
    fn a_sub_agent_on_another_engine_is_refused_a_disabled_default_instance() {
        let dir = tempfile::tempdir().unwrap();
        let codex = EngineChoice::parse("codex").unwrap();
        let claude = EngineChoice::parse("claude").unwrap();
        let spec = codex.instances();
        let book = serde_json::json!({"version":1,"instances":{"codex":{
            "driver":"codex","home":{"managed":spec.home},"auth":spec.auth[0],"enabled":false
        }},"removed":[]});
        std::fs::write(dir.path().join("providers.json"), book.to_string()).unwrap();
        let work = AccountId::parse("travail-1").unwrap();
        let agents = Agents::new(
            dir.path().to_path_buf(),
            Flags::default(),
            EngineIdentity::account(work.clone()),
            claude,
        );
        let refused = agents.identity_for(codex).unwrap_err();
        assert!(refused.contains("disabled"), "{refused}");
        // On its own engine, the task's account goes with it.
        assert_eq!(agents.identity_for(claude).unwrap().account, work);
    }

    /// A Claude sub-agent of a Codex task runs on Claude's main instance: down to the
    /// configuration its engine starts with, it may run on the CLI's login. The task's own
    /// engine keeps the task's identity exactly, here one that does not allow it.
    #[test]
    fn a_claude_sub_agent_of_another_engine_may_run_on_the_cli_login() {
        let dir = tempfile::tempdir().unwrap();
        let codex = EngineChoice::parse("codex").unwrap();
        let claude = EngineChoice::parse("claude").unwrap();
        let agents = Agents::new(
            dir.path().to_path_buf(),
            Flags::default(),
            EngineIdentity::account(AccountId::default()),
            codex,
        );
        let delegated = agents.identity_for(claude).unwrap();
        let config = claude_identity_config(dir.path(), &delegated).unwrap();
        assert_eq!(config.cli_fallback.as_deref(), Some(dir.path()));
        let own = Agents::new(
            dir.path().to_path_buf(),
            Flags::default(),
            EngineIdentity::account(AccountId::default()),
            claude,
        );
        let config =
            claude_identity_config(dir.path(), &own.identity_for(claude).unwrap()).unwrap();
        assert_eq!(config.cli_fallback, None);
    }

    #[test]
    fn grok_offers_device_auth_without_a_paid_key_and_never_replaces_a_named_account() {
        let grok = EngineChoice::parse("grok").unwrap();
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(grok.isolation(), Isolation::Kernel);
        assert!(grok.has_accounts());
        assert_eq!(
            grok.instances().auth,
            [crate::providers::AuthMethod::Subscription]
        );
        assert!(grok.instances().endpoints.is_empty());
        assert!(grok.instances().env.is_empty());
        assert!(grok.program_env().is_some());
        let gone = AccountId::parse("deleted").unwrap();
        assert!(grok.require_account(dir.path(), &gone).is_err());
        let missing = EngineIdentity {
            account: gone,
            cli_fallback: true,
            ..Default::default()
        };
        assert!(models(grok, &missing, dir.path()).is_err());
        let home = EngineIdentity {
            home: Some(dir.path().into()),
            ..Default::default()
        };
        assert!(models(grok, &home, dir.path()).is_err());
    }

    #[test]
    fn a_codex_account_that_is_gone_is_refused_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let gone = AccountId::parse("travail-1").unwrap();
        let codex = EngineChoice::parse("codex").unwrap();
        let error = codex.require_account(dir.path(), &gone).unwrap_err();
        assert!(
            error.contains("ChatGPT") && error.contains("travail-1"),
            "{error}"
        );
        assert!(codex
            .require_account(dir.path(), &AccountId::default())
            .is_ok());
        let error = models(codex, &EngineIdentity::account(gone), dir.path()).unwrap_err();
        assert!(error.contains("travail-1"), "{error}");
    }

    /// The window reads this shape (`isEngineDescriptor` of `platform/harness.ts`).
    #[test]
    fn the_window_reads_each_engine_with_its_logo_account_and_mode_names() {
        let mut expected = json!([
                { "id": "codex", "name": "Codex", "logo": "openai", "provider": "chatgpt",
                  "providerName": "ChatGPT", "accounts": true, "modeNames": {}, "trial": false, "isolation": "kernel",
                  "apiEndpoints": [
                    { "id": "openai", "name": "OpenAI", "variable": "OPENAI_API_KEY" },
                    { "id": "openrouter", "name": "OpenRouter", "variable": "OPENROUTER_API_KEY" } ] },
                { "id": "claude", "name": "Claude Code", "logo": "anthropic", "provider": "claude",
                  "providerName": "Claude", "accounts": true, "modeNames": { "full": "Bypass permissions" }, "trial": false,
                  "isolation": "kernel",
                  "apiEndpoints": [
                    { "id": "anthropic", "name": "Anthropic", "variable": "ANTHROPIC_API_KEY" },
                    { "id": "openrouter", "name": "OpenRouter", "variable": "OPENROUTER_API_KEY" } ] },
                { "id": "openrouter", "name": "OpenRouter", "logo": "openrouter", "provider": "openrouter",
                  "providerName": "OpenRouter", "accounts": false, "modeNames": {}, "trial": false, "isolation": "kernel",
                  "apiEndpoints": [{ "id": "openrouter", "name": "OpenRouter", "variable": "OPENROUTER_API_KEY" }],
                  "api": true },
                { "id": "grok", "name": "Grok", "logo": "grok", "provider": "grok",
                  "providerName": "Grok", "accounts": true, "modeNames": {}, "trial": false,
                  "isolation": "kernel", "apiEndpoints": [], "loginMethods": ["device"] },
                { "id": "opencode", "name": "OpenCode", "logo": "opencode", "provider": "opencode",
                  "providerName": "OpenCode", "accounts": false, "modeNames": {}, "trial": false,
                  "isolation": "kernel", "apiEndpoints": [], "terminalLogin": true },
        ]);
        expected[0]["loginMethods"] = if orcharness_kernel_sandbox::HOST_BUILD {
            json!(["device"])
        } else {
            json!(["browser", "device"])
        };
        if cfg!(feature = "agy") {
            expected.as_array_mut().unwrap().push(json!(
                { "id": "agy", "name": "Antigravity", "logo": "antigravity", "provider": "agy",
                  "providerName": "Antigravity", "accounts": false, "modeNames": {}, "trial": true, "native": true,
                  "isolation": "native",
                  "apiEndpoints": [] }
            ));
        }
        assert_eq!(serde_json::to_value(descriptors()).unwrap(), expected);
    }

    /// What each endpoint's engine gets, as the host builds its configuration.
    #[test]
    fn an_openrouter_identity_sets_each_engine_up_for_the_gateway() {
        use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("instances/x");
        let key = |name: &str| {
            SecretEnv::new(vec![(
                name.into(),
                SecretValue::new("sk-or-v1-fake0123".into()),
            )])
        };
        let identity = |name: &str| EngineIdentity {
            account: AccountId::default(),
            home: Some(home.clone()),
            secret_env: key(name),
            endpoint: Some(crate::providers::Endpoint::Openrouter),
            cli_fallback: false,
        };
        let claude = claude_identity_config(dir.path(), &identity("ANTHROPIC_AUTH_TOKEN")).unwrap();
        assert_eq!(
            claude.gateway,
            Some(orcharness_kernel_engine_claude::Gateway::OpenRouter)
        );
        assert_eq!(claude.config_dir, home);
        let command = claude.base_command().unwrap();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env("ANTHROPIC_API_KEY").as_deref(), Some(""));
        assert_eq!(
            env("ANTHROPIC_AUTH_TOKEN").as_deref(),
            Some("sk-or-v1-fake0123")
        );
        assert_eq!(
            env("ANTHROPIC_BASE_URL").as_deref(),
            Some("https://openrouter.ai/api")
        );
        let codex =
            codex_identity_config(dir.path(), &identity("OPENROUTER_API_KEY"), None).unwrap();
        assert_eq!(
            codex.gateway,
            Some(orcharness_kernel_engine_codex::Gateway::OpenRouter)
        );
        assert!(codex.cli_home.is_none() && codex.codex_home == home);
        // The direct API: no gateway, the key under its own name.
        let direct = EngineIdentity {
            endpoint: Some(crate::providers::Endpoint::Anthropic),
            ..identity("ANTHROPIC_API_KEY")
        };
        assert_eq!(
            claude_identity_config(dir.path(), &direct).unwrap().gateway,
            None
        );
    }

    /// Without the feature `agy`, the registry has no native engine: Antigravity is
    /// unknown to every path that names an engine, and nothing withholds it.
    #[cfg(not(feature = "agy"))]
    #[test]
    fn a_build_without_agy_knows_no_native_engine() {
        let kernel = ["codex", "claude", "openrouter", "grok", "opencode"];
        assert_eq!(ENGINE_IDS.as_slice(), kernel);
        for id in kernel {
            let engine = EngineChoice::parse(id).unwrap();
            assert_eq!(engine.agent_engines(), kernel, "{id}");
            assert!(engine.withheld_engines().is_empty(), "{id}");
        }
        let refused = EngineChoice::parse("agy").unwrap_err();
        assert!(
            refused.starts_with("engine agy is not plugged"),
            "{refused}"
        );
        assert!(EngineChoice::of_provider("agy").is_none());
    }

    /// A kernel-isolated session offers every kernel engine of the registry, OpenCode
    /// included, never the native one, which it refuses by name; a native session keeps
    /// every engine but the native ACP agents on trial.
    #[cfg(feature = "agy")]
    #[test]
    fn delegate_offers_the_engines_its_session_isolation_allows() {
        assert_eq!(
            ENGINE_IDS.as_slice(),
            ["codex", "claude", "openrouter", "grok", "opencode", "agy"]
        );
        let kernel = ["codex", "claude", "openrouter", "grok", "opencode"];
        for id in kernel {
            let engine = EngineChoice::parse(id).unwrap();
            assert_eq!(engine.agent_engines(), kernel, "{id}");
            assert_eq!(engine.withheld_engines(), ["agy"], "{id}");
        }
        let agy = EngineChoice::parse("agy").unwrap();
        assert_eq!(agy.agent_engines(), kernel);
        assert_eq!(agy.withheld_engines(), ["agy"]);
        let agents = |id: &str| {
            Agents::new(
                PathBuf::from("/nowhere"),
                Flags::default(),
                EngineIdentity::default(),
                EngineChoice::parse(id).unwrap(),
            )
        };
        assert_eq!(agents("codex").engines(), kernel);
        assert_eq!(agents("codex").withheld(), ["agy"]);
        assert_eq!(agents("opencode").engines(), kernel);
        // Never connected from a kernel session, whatever reaches it.
        let refused = agents("codex")
            .connect("agy", Path::new("/nowhere"), "", None)
            .err()
            .unwrap();
        assert!(refused.contains("outside the isolated kernel"), "{refused}");
    }

    /// OpenCode is a kernel engine of the registry, driven over ACP: offered without dev
    /// mode, signed in from its own terminal, its sessions acting through `run_code` only.
    #[test]
    fn opencode_is_a_kernel_engine_driven_over_acp() {
        let opencode = EngineChoice::parse("opencode").unwrap();
        assert_eq!(opencode.isolation(), Isolation::Kernel);
        assert!(!opencode.is_native() && !opencode.0.trial);
        assert!(matches!(opencode.0.driver, Driver::Acp(agent) if agent.id == "opencode"));
        assert_eq!(opencode.agent_setup().unwrap().id, "opencode");
        assert_eq!(opencode.confirm_isolation(false), Ok(Isolation::Kernel));
        assert!(opencode.confirm_isolation(true).is_err());
        let view = serde_json::to_value(opencode.0).unwrap();
        assert_eq!(view["terminalLogin"], true);
        assert!(view.get("native").is_none(), "{view}");
        // Neither an engine without a setup of orcharness's nor a native one says so.
        for id in ENGINE_IDS.iter().filter(|id| **id != "opencode") {
            let view = serde_json::to_value(EngineChoice::parse(id).unwrap().0).unwrap();
            assert!(view.get("terminalLogin").is_none(), "{id}");
        }
    }
}
