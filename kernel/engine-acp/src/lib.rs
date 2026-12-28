//! Agents of the Agent Client Protocol (<https://agentclientprotocol.com>, version 1):
//! JSON-RPC 2.0 over the agent's stdio, orcharness being the client. One agent process
//! per task, one ACP session in it: the conversation spans turns, like a Codex thread.
//!
//! The model acts only through orcharness's kernel:
//! - `run_code` (and `delegate`) is an MCP server orcharness hosts, handed to the agent in
//!   `session/new`; the agent reaches it through a stdio bridge ([`bridge`]), the only
//!   transport every ACP agent has, which needs no port the engine sandbox would refuse;
//! - `fs/*` and `terminal/*`, which orcharness declares, become `run_code` cells written by
//!   orcharness ([`client`]): the policy, the cards of the mode and the kernel apply to them;
//! - `session/request_permission` is answered by orcharness ([`check::permission_answer`]):
//!   the card is the one of the cell that does the work, never a second one.
//!
//! ACP does not list an agent's own tools. An agent is started only if it is an entry
//! of [`AGENTS`] answering `initialize` with the name and validated version of that
//! entry ([`check::check_initialize`]), launched with the arguments and environment
//! that keep it on orcharness's tools ([`opencode`]); during a turn, one of its tools that edits, runs or reads without
//! going through orcharness stops the session ([`check::Tracker`]).
#![deny(missing_docs)]

pub mod bridge;
pub mod catalog;
pub mod check;
pub mod client;
pub mod engine;
pub mod grok;
pub mod machine;
// Answered by the bridge, which only serves on Unix (`bridge::Bridge::start`).
#[cfg_attr(not(unix), allow(dead_code))]
mod mcp;
#[cfg(feature = "agy")]
pub mod native;
pub mod opencode;
pub mod rpc;
pub mod setup;

#[cfg(all(test, unix))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

pub use orcharness_kernel_sandbox::EngineSandbox;

use orcharness_kernel_core::engine_env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Whether this build compiles the native ACP agents ([`native`], feature `agy`), whose
/// modules then count in the contracts of this crate.
pub const NATIVE: bool = cfg!(feature = "agy");

/// The ACP version orcharness speaks (`protocolVersion` of `initialize`).
pub const PROTOCOL_VERSION: u64 = 1;

/// Name of the MCP server orcharness hosts for the agent; the model sees `run_code` and
/// `delegate` under it. Neutral, like Claude Code's (DEV-ESC-60).
pub const MCP_SERVER: &str = "kernel";

/// An ACP agent orcharness knows: how it is found and started, and what it must say it is.
#[derive(Debug)]
pub struct AcpAgent {
    /// Its id in the registry, the journal (`engine.<id>.…` events), the commands and
    /// `delegate`: never renamed once shipped.
    pub id: &'static str,
    /// Display name offered to users choosing an agent.
    pub name: &'static str,
    /// Key of the logo the window draws; an unknown key gets the generic one.
    pub logo: &'static str,
    /// The program on this machine (its own login lives with it), given the data
    /// directory, where orcharness may have installed it.
    pub program: fn(&Path) -> OsString,
    /// Its arguments: ACP over stdio; with `env`, its own editing and shell tools off.
    pub args: &'static [&'static str],
    /// `agentInfo.name` it answers to `initialize`.
    pub agent_name: &'static str,
    /// `agentInfo.version` validated with `args` by its contract test: any other is refused,
    /// unless the program chosen for it runs another ([`AcpConfig::accepted_versions`]).
    pub version: &'static str,
    /// Its own variables, given its folder in the data directory, whose subfolders it
    /// creates: where it keeps its configuration, login and data, and what keeps it on
    /// orcharness's tools. Set on top of the launch environment.
    pub env: fn(&Path) -> std::io::Result<AgentEnv>,
    /// It talks to a server of its own on the loopback: under the engine sandbox it gets
    /// `Services::EngineLoopback` (Seatbelt: the machine's loopback; Linux: a network
    /// namespace of its own, the machine's ports of [`AcpConfig::loopback_ports`] forwarded).
    pub loopback: bool,
    /// What orcharness does for it outside its sessions: install it, read its version, and
    /// its providers' connections ([`setup`]); `None`: nothing, its user does it.
    pub setup: Option<&'static setup::AgentSetup>,
    /// An agent of this machine that no contract test validated ([`on_machine`]): its program,
    /// arguments and sign-in. Its version is not checked; the engine sandbox confines it, always.
    pub found: Option<&'static machine::Found>,
}

/// Whether this machine's backend can give an agent a loopback under the engine
/// sandbox (`Services::EngineLoopback`): Seatbelt can; Linux can when its launcher
/// gives a network namespace of its own (`loopback_status`); an AppContainer never
/// can. Never unsandboxed instead.
pub fn loopback_confinable() -> bool {
    orcharness_kernel_sandbox::loopback_status().is_ok()
}

/// The refusal of an agent with a local server ([`AcpAgent::loopback`]) where
/// [`loopback_confinable`] is false: the missing prerequisite and what to do, in the
/// user's language.
pub fn loopback_unsandboxable(agent: &str) -> String {
    let missing = orcharness_kernel_sandbox::loopback_status()
        .err()
        .unwrap_or("sandbox loopback unavailable");
    format!(
        "{agent} does not run under the engine sandbox here: its local server needs a \
         confined loopback, refused on this machine ({missing}). To use it here, \
         turn off the engine.sandbox flag (Config → Sandbox says how): the kernel stays isolated."
    )
}

/// Variables of an agent, set in this order.
pub type AgentEnv = Vec<(OsString, OsString)>;

/// No variable of its own.
pub fn no_env(_: &Path) -> std::io::Result<AgentEnv> {
    Ok(Vec::new())
}

/// The ACP agents orcharness can start, one registry entry each (`orcharness-kernel-host`), each
/// validated by its contract test.
pub static AGENTS: &[AcpAgent] = &[opencode::OPENCODE];

/// The agents of this machine besides [`AGENTS`]: those of the official registry that are
/// installed, and those the user declares ([`machine`]). Read once, when the
/// registry of engines is; what is wrong with the user's file is said on the error output.
pub fn on_machine() -> &'static [AcpAgent] {
    static FOUND: std::sync::LazyLock<Vec<AcpAgent>> = std::sync::LazyLock::new(|| {
        let path = orcharness_kernel_platform::shell_path::login_path();
        let folder = machine::config_dir();
        let (found, problems) = machine::found(folder.as_deref(), &path);
        for problem in problems {
            eprintln!("ACP agent left out: {problem}");
        }
        found.into_iter().map(of_machine).collect()
    });
    &FOUND
}

/// The entry of `found`, kept as long as the registry is.
pub fn of_machine(found: machine::Found) -> AcpAgent {
    let found: &'static machine::Found = Box::leak(Box::new(found));
    AcpAgent {
        id: &found.agent.id,
        name: &found.agent.name,
        logo: &found.agent.id,
        program: |_| OsString::new(),
        args: &[],
        agent_name: &found.agent.name,
        version: "",
        env: no_env,
        loopback: false,
        setup: None,
        found: Some(found),
    }
}

/// The agent of `id`.
pub fn agent(id: &str) -> Option<&'static AcpAgent> {
    AGENTS.iter().find(|agent| agent.id == id)
}

/// Agents are started one at a time, until they answer `initialize`: two OpenCode
/// started together on a new data folder both create its database, and one fails
/// (`CREATE TABLE` of a table the other has just made, seen with 2.2.6).
fn starting() -> std::sync::MutexGuard<'static, ()> {
    static STARTING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    STARTING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// `name` along the PATH of the user's login shell, else the bare name.
pub fn program_on_path(name: &str) -> OsString {
    let path = orcharness_kernel_platform::shell_path::login_path();
    orcharness_kernel_platform::shell_path::find_all(name, &path)
        .into_iter()
        .next()
        .map_or_else(|| name.into(), PathBuf::into_os_string)
}

/// Launch settings and protocol expectations for one ACP agent.
#[derive(Debug, Clone)]
pub struct AcpConfig {
    /// Registry entry that controls command discovery and protocol validation.
    pub agent: &'static AcpAgent,
    /// Program and its arguments: the agent's, or a scripted agent in tests.
    pub program: Vec<OsString>,
    /// Added to the agent's environment.
    pub env: Vec<(OsString, OsString)>,
    /// Vault values applied last, never rendered by Debug nor written to configuration.
    pub secret_env: orcharness_kernel_core::engine_env::SecretEnv,
    /// The agent's folder in the data directory: its temporary files and the bridge
    /// of the MCP server, the only one it may write under the engine sandbox.
    pub work_dir: PathBuf,
    /// Kernel helpers announced to the model, from the flags.
    pub capabilities: orcharness_kernel_core::engine::Capabilities,
    /// The project rules orcharness read for the task (`Task::rules`).
    pub rules: Option<String>,
    /// Operator note after the instructions (the recap of a reopened task).
    pub extra_instructions: Option<String>,
    /// Flag `engine.sandbox`: the agent runs under the engine profile.
    pub sandbox: Option<EngineSandbox>,
    /// For an agent with a local server under the engine sandbox on Linux: the
    /// machine's local ports it reaches, beside those of its configuration
    /// ([`opencode::local_ports`], read when it starts).
    pub loopback_ports: Vec<u16>,
    /// `initialize`, `session/new` and the other requests outside a turn.
    pub request_timeout: Duration,
    /// Model chosen in the composer; `None` keeps the agent's.
    pub model: Option<String>,
    /// Reasoning effort chosen with it, for an agent whose session offers one.
    pub effort: Option<String>,
    /// The login of the machine's own CLI, in the file that CLI keeps it in: the agent reads
    /// and renews it there ([`grok`]). `None`: the login of its own folder.
    pub borrowed_login: Option<PathBuf>,
    /// The versions `initialize` may answer ([`check::check_initialize`]): the agent's
    /// validated one alone, as the contract test runs it. The app, the CLI and the bench
    /// ([`opencode::on_machine`]) set the version of the program they chose, the machine's
    /// latest when orcharness runs it (DEV-ESC-82, `orcharness_kernel_core::engine_program`).
    pub accepted_versions: Vec<String>,
}

/// Installation files must stay separate from the task, harness data and
/// writable sign-in folders, including when a parent is a symbolic link.
fn check_python_installation<'a>(
    root: &Path,
    protected: impl Iterator<Item = &'a PathBuf>,
) -> std::io::Result<()> {
    use orcharness_kernel_sandbox::resolve_existing;

    let denied = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "Install the ACP agent in a dedicated Python environment outside the project, harness data and login folders.",
        )
    };
    let root = resolve_existing(root).map_err(|_| denied())?;
    for path in protected {
        let path = resolve_existing(path).map_err(|_| denied())?;
        if path.starts_with(&root) || root.starts_with(path) {
            return Err(denied());
        }
    }
    Ok(())
}

impl AcpConfig {
    /// Resolves the agent's default launch command and validated protocol identity.
    pub fn new(agent: &'static AcpAgent, data_dir: &Path) -> Self {
        let program = match agent.found {
            Some(found) => {
                let args = found.agent.args.iter().map(OsString::from);
                std::iter::once(found.program.clone().into_os_string())
                    .chain(args)
                    .collect()
            }
            None => {
                let mut program = vec![(agent.program)(data_dir)];
                program.extend(agent.args.iter().map(OsString::from));
                program
            }
        };
        Self {
            agent,
            program,
            env: Vec::new(),
            secret_env: Default::default(),
            work_dir: data_dir.join("acp").join(agent.id),
            capabilities: Default::default(),
            rules: None,
            extra_instructions: None,
            sandbox: None,
            loopback_ports: Vec::new(),
            request_timeout: Duration::from_secs(30),
            model: None,
            effort: None,
            borrowed_login: None,
            accepted_versions: vec![agent.version.to_owned()],
        }
    }

    /// Runs `program` instead of the one the agent's entry finds, its arguments kept; only
    /// the `accepted` versions pass `initialize`.
    pub fn with_program(mut self, program: OsString, accepted: Vec<String>) -> Self {
        match self.program.first_mut() {
            Some(first) => *first = program,
            None => self.program.push(program),
        }
        self.accepted_versions = accepted;
        self
    }

    /// Its session opens in an empty folder: the project is the kernel's alone to read, for an
    /// agent of the machine, whose tools are not known, and for Grok ([`grok`]).
    pub fn apart(&self) -> bool {
        self.agent.found.is_some() || self.agent.id == grok::GROK.id
    }

    /// Instructions of orcharness mode, the same block as every engine gets.
    pub fn instructions(&self) -> String {
        orcharness_kernel_core::engine::compose_instructions(
            &self.capabilities.instructions(),
            self.rules.as_deref(),
            self.extra_instructions.as_deref(),
        )
    }

    /// The agent's command, under the engine sandbox when the flag is on. Its working
    /// directory is its folder: each session gets the task's in `session/new`.
    pub fn command(&self) -> std::io::Result<Command> {
        std::fs::create_dir_all(&self.work_dir)?;
        orcharness_kernel_platform::restrict_dir(&self.work_dir)?;
        let (program, leading) = self
            .program
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty ACP agent program"))?;
        let (mut command, sandbox_tmp) = match &self.sandbox {
            Some(sandbox) => {
                if self.agent.loopback && !loopback_confinable() {
                    return Err(std::io::Error::other(loopback_unsandboxable(
                        self.agent.name,
                    )));
                }
                let binary =
                    orcharness_kernel_sandbox::resolve_program(program).ok_or_else(|| {
                        std::io::Error::other(format!("{} not found: {program:?}", self.agent.name))
                    })?;
                let tmp = self.work_dir.join("tmp");
                std::fs::create_dir_all(&tmp)?;
                let mut writable = vec![self.work_dir.clone()];
                writable.extend(self.sign_in()?);
                let mut profile = sandbox.profile(&binary, &writable);
                if let Some(login) = &self.borrowed_login {
                    if grok::cli_unconfinable(true) {
                        return Err(std::io::Error::other(grok::CLI_UNCONFINABLE_REASON));
                    }
                    profile.writable_siblings = vec![login.clone()];
                }
                // A virtual environment is part of this declared program only.
                // A program override must never inherit its installation.
                if let Some(found) = self.agent.found.filter(|found| found.program == binary) {
                    let files = found.python_installation();
                    if let Some(config) = files.first() {
                        let root = config
                            .parent()
                            .ok_or_else(|| std::io::Error::other("missing Python installation"))?;
                        check_python_installation(
                            root,
                            sandbox
                                .denied
                                .iter()
                                .chain(&sandbox.writable)
                                .chain(&writable),
                        )?;
                        profile.readable.extend(files);
                    }
                }
                // Whether it has a local server is not known: it may, where that is confined.
                let loopback = self.agent.found.is_some() && loopback_confinable();
                if self.agent.loopback || loopback {
                    profile.services = orcharness_kernel_sandbox::Services::EngineLoopback;
                    profile.loopback_ports = self.loopback_ports.clone();
                    if self.agent.id == opencode::OPENCODE.id {
                        profile
                            .loopback_ports
                            .extend(opencode::local_ports(&self.work_dir));
                    }
                }
                let command = orcharness_kernel_sandbox::command(&binary, leading, &profile)
                    .map_err(std::io::Error::other)?;
                (command, Some(tmp))
            }
            None if self.agent.found.is_some() => {
                return Err(std::io::Error::other(format!(
                    "{} has tools of its own that orcharness did not check: it runs under the \
                     engine sandbox only (flag engine.sandbox)",
                    self.agent.name
                )));
            }
            None => {
                let mut command = Command::new(program);
                command.args(leading);
                (command, None)
            }
        };
        self.prepare(&mut command, sandbox_tmp.as_deref())?;
        self.apply_vault_env(&mut command)?;
        Ok(command)
    }

    /// What every command of the agent gets, a session or not ([`setup`]): its folder as
    /// working directory, the login shell's PATH and an explicit environment.
    fn prepare(&self, command: &mut Command, sandbox_tmp: Option<&Path>) -> std::io::Result<()> {
        apply_inherited_env(command);
        command.current_dir(&self.work_dir);
        if let Some(tmp) = sandbox_tmp {
            command.env("TMPDIR", tmp);
            orcharness_kernel_sandbox::set_home(command, &self.work_dir, tmp);
        }
        command.envs(self.setup_agent_env()?);
        Ok(())
    }

    fn setup_agent_env(&self) -> std::io::Result<AgentEnv> {
        std::fs::create_dir_all(&self.work_dir)?;
        orcharness_kernel_platform::restrict_dir(&self.work_dir)?;
        let mut env = (self.agent.env)(&self.work_dir)?;
        if let Some(found) = self.agent.found {
            self.sign_in()?;
            env.push(("HOME".into(), self.work_dir.join("home").into_os_string()));
            for name in &found.agent.inherit {
                if let Some(value) = std::env::var_os(name) {
                    env.push((name.into(), value));
                }
            }
            let own = found.agent.env.iter();
            env.extend(own.map(|(name, value)| (name.into(), value.into())));
        }
        if let Some(login) = &self.borrowed_login {
            env.push(("GROK_AUTH_PATH".into(), login.clone().into_os_string()));
        }
        env.extend_from_slice(&self.env);
        Ok(env)
    }

    /// The home of an agent of the machine, its sign-in linked from the user's: what it reads
    /// and writes there.
    fn sign_in(&self) -> std::io::Result<Vec<PathBuf>> {
        let Some(found) = self.agent.found else {
            return Ok(Vec::new());
        };
        let own = self.work_dir.join("home");
        std::fs::create_dir_all(&own)?;
        let mut linked = Vec::new();
        let home = orcharness_kernel_platform::home_dir();
        for (place, real) in home.map_or_else(Vec::new, |home| found.agent.links(&home)) {
            let real = real.canonicalize()?;
            let link = own.join(place);
            if let Some(parent) = link.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // One of an earlier start, or of a sign-in that moved.
            if link.symlink_metadata().is_ok_and(|info| info.is_symlink()) {
                std::fs::remove_file(&link)?;
            }
            if !link.exists() {
                #[cfg(unix)]
                std::os::unix::fs::symlink(&real, &link)?;
                linked.push(real);
            }
        }
        Ok(linked)
    }

    fn apply_vault_env(&self, command: &mut Command) -> std::io::Result<()> {
        self.secret_env
            .apply(command, &["OPENROUTER_API_KEY"])
            .map_err(std::io::Error::other)
    }
}

const INHERITED_ENV: &[&str] = &[
    "LANG",
    "LC_ALL",
    "LC_ADDRESS",
    "LC_COLLATE",
    "LC_CTYPE",
    "LC_IDENTIFICATION",
    "LC_MEASUREMENT",
    "LC_MESSAGES",
    "LC_MONETARY",
    "LC_NAME",
    "LC_NUMERIC",
    "LC_PAPER",
    "LC_TELEPHONE",
    "LC_TIME",
    "TZ",
    "TERM",
    "COLORTERM",
    // A network that needs a proxy or its own certificate authority.
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "CURL_CA_BUNDLE",
    "NODE_OPTIONS",
    #[cfg(target_os = "macos")]
    "__CF_USER_TEXT_ENCODING",
    #[cfg(windows)]
    "SystemRoot",
    #[cfg(windows)]
    "windir",
    #[cfg(windows)]
    "ComSpec",
    #[cfg(windows)]
    "PATHEXT",
];

/// Starts an ACP command from an empty environment and adds only shared launch variables.
/// Callers add the agent's profile or private probe folders afterwards.
pub fn apply_inherited_env(command: &mut Command) {
    // A program installed by npm needs `node` from the login shell's PATH.
    command
        .env_clear()
        .env("PATH", orcharness_kernel_platform::shell_path::login_path());
    for &name in INHERITED_ENV {
        if let Some(value) =
            std::env::var_os(name).filter(|value| engine_env::passes(name.as_ref(), value))
        {
            command.env(name, value);
        }
    }
}

fn same_env_name(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Report the launcher variables tracked by the journal using the environment sent at spawn.
fn withheld_env(command: &Command) -> Vec<String> {
    let mut names: Vec<_> = std::env::vars_os()
        .filter(|(name, value)| {
            (same_env_name(name, OsStr::new("NODE_OPTIONS")) || !engine_env::passes(name, value))
                && !command
                    .get_envs()
                    .any(|(key, set)| same_env_name(key, name) && set == Some(value.as_os_str()))
        })
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.dedup();
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bash has the same file (`bash/tests/workspace_guard.rs` lets it share no crate): an agent
    /// found by one harness and not by the other would be a surprise.
    #[test]
    fn both_harnesses_have_the_same_agents_of_the_machine() {
        let bash = include_str!("../../../bash/src/acp_agents.rs");
        assert!(
            include_str!("machine.rs") == bash,
            "copy one onto the other"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_python_installation_is_separate_from_projects_and_accounts() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let tools = temp.path().join("tools");
        let project = temp.path().join("project");
        let data = temp.path().join("data");
        let login = temp.path().join("login");
        for path in [&tools, &project, &data, &login] {
            std::fs::create_dir(path).unwrap();
        }
        let alias = temp.path().join("alias");
        symlink(&project, &alias).unwrap();
        let separate =
            |path: &Path| check_python_installation(path, [&project, &data, &login].into_iter());
        separate(&tools).unwrap();
        for path in [
            temp.path().to_path_buf(),
            data.join("python"),
            project.clone(),
            alias.join(".venv"),
            login.clone(),
        ] {
            assert_eq!(
                separate(&path).unwrap_err().kind(),
                std::io::ErrorKind::PermissionDenied
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn agent_commands_do_not_inherit_secrets_or_launcher_options() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&AGENT, dir.path());
        let args = [
            "-c",
            r#"test -z "${ACP_TEST_UNRELATED_API_TOKEN+x}" && test -z "${NODE_PATH+x}""#,
        ];
        config.program = ["/bin/sh"]
            .into_iter()
            .chain(args)
            .map(Into::into)
            .collect();
        let variables = [
            ("ACP_TEST_UNRELATED_API_TOKEN", "dummy"),
            ("NODE_PATH", "/outside/node_modules"),
        ];
        let previous = variables.map(|(name, value)| {
            let previous = std::env::var_os(name);
            std::env::set_var(name, value);
            (name, previous)
        });
        let results = [config.command(), config.side_command(&args)]
            .map(|command| command.and_then(|mut command| command.status()));
        for (name, value) in previous {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        for result in results {
            assert!(result.unwrap().success());
        }
    }

    #[test]
    fn agent_commands_keep_the_login_path_and_allowlisted_variables() {
        let dir = tempfile::tempdir().unwrap();
        let config = AcpConfig::new(&AGENT, dir.path());
        let previous = std::env::var_os("LC_TIME");
        std::env::set_var("LC_TIME", "C");
        let commands = [config.command(), config.side_command(&["--version"])];
        match previous {
            Some(value) => std::env::set_var("LC_TIME", value),
            None => std::env::remove_var("LC_TIME"),
        }
        let path = orcharness_kernel_platform::shell_path::login_path();
        for command in commands {
            let command = command.unwrap();
            let env: std::collections::HashMap<_, _> = command.get_envs().collect();
            assert_eq!(env[std::ffi::OsStr::new("PATH")], Some(path.as_os_str()));
            assert_eq!(env[std::ffi::OsStr::new("LC_TIME")], Some("C".as_ref()));
        }
    }

    static AGENT: AcpAgent = AcpAgent {
        found: None,
        id: "essai",
        name: "Essai",
        logo: "",
        program: |_| "agent".into(),
        args: &["acp", "--no-tools"],
        agent_name: "essai",
        version: "1.0.0",
        env: no_env,
        loopback: false,
        setup: None,
    };

    #[test]
    fn the_agent_starts_with_its_arguments_in_its_own_folder() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&AGENT, dir.path());
        config.env.push(("AGENT_FLAG".into(), "1".into()));
        let command = config.command().unwrap();
        assert_eq!(command.get_program(), "agent");
        let args: Vec<_> = command.get_args().collect();
        assert_eq!(args, ["acp", "--no-tools"]);
        assert_eq!(
            command.get_current_dir(),
            Some(dir.path().join("acp/essai").as_path())
        );
        assert!(command
            .get_envs()
            .any(|(k, v)| k == "AGENT_FLAG" && v == Some("1".as_ref())));
        assert!(config.work_dir.is_dir());
    }

    #[test]
    fn another_program_keeps_the_agents_arguments_and_its_version_alone() {
        let dir = tempfile::tempdir().unwrap();
        let config = AcpConfig::new(&AGENT, dir.path());
        assert_eq!(config.accepted_versions, ["1.0.0"]);
        let config = config.with_program("/opt/agent".into(), vec!["1.1.0".into()]);
        assert_eq!(config.program, ["/opt/agent", "acp", "--no-tools"]);
        assert_eq!(config.accepted_versions, ["1.1.0"]);
    }

    #[test]
    fn an_agent_with_a_local_server_is_refused_where_the_loopback_cannot_be_confined() {
        static LOCAL: AcpAgent = AcpAgent {
            found: None,
            loopback: true,
            ..AGENT
        };
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&LOCAL, dir.path());
        config.sandbox = Some(EngineSandbox::default());
        assert_eq!(
            loopback_confinable(),
            orcharness_kernel_sandbox::loopback_status().is_ok()
        );
        let refusal = loopback_unsandboxable("Essai");
        assert!(refusal.contains("engine.sandbox"), "{refusal}");
        if let Err(missing) = orcharness_kernel_sandbox::loopback_status() {
            assert!(refusal.contains(missing), "{refusal}");
        }
        let result = config.command().map(drop).map_err(|e| e.to_string());
        if loopback_confinable() {
            // Seatbelt or a network namespace holds it: not refused for it (the program is
            // missing here).
            assert_ne!(result, Err(refusal));
        } else {
            // Said before anything starts, with what to do; never started unsandboxed instead.
            assert_eq!(result, Err(refusal));
        }
    }

    #[test]
    fn the_instructions_are_those_of_every_engine_with_the_rules() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = AcpConfig::new(&AGENT, dir.path());
        config.rules = Some("# Project rules\nUse tabs.".into());
        let text = config.instructions();
        assert!(text.starts_with(orcharness_kernel_core::engine::INSTRUCTIONS));
        assert!(text.contains("Use tabs."));
    }
}
