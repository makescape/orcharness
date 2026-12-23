//! How orcharness runs `codex app-server`: mode, disabled features, command, login, connection.

use crate::auth;
use crate::catalog::{MODEL_CATALOG_FILE, SEND_MESSAGE_TO_USER_ASYNC};
use crate::client::{AppServer, ClientError};
use crate::release::{
    choose_program, default_program, prefer_installed, version_from_user_agent, CODEX_VERSION,
};
use orcharness_kernel_core::compat::Manifest;
use orcharness_kernel_core::engine::WebSearchSandbox;
use orcharness_kernel_core::engine_program::ProgramChoice;
use orcharness_kernel_core::harness::AgentDeadline;
use orcharness_kernel_sandbox::EngineSandbox;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Codex features that would give the model tools outside the harness.
/// An unknown name makes app-server refuse to start, which is the safe failure.
pub const DISABLED_FEATURES: &[&str] = &[
    "shell_tool",
    "unified_exec",
    "shell_snapshot",
    "apps",
    "plugins",
    "remote_plugin",
    "browser_use",
    "browser_use_external",
    "in_app_browser",
    "computer_use",
    "image_generation",
    "multi_agent",
    "hooks",
    "tool_suggest",
    "view_image",
    "sleep_tool",
    "skill_search",
    "skill_mcp_dependency_install",
    "goals",
    SEND_MESSAGE_TO_USER_ASYNC,
];
// `code_mode_host` stays on: Codex 0.164 models call every tool, `run_code`
// included, from code run in `codex-code-mode-host`; without it the dynamic
// tool is unreachable ("Code Mode will fail closed").

/// Which harness runs the model's actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// orcharness: Codex tools off, one dynamic tool `run_code` run in orcharness's kernel.
    Orcharness,
    /// Codex as shipped: its own shell and patch tools, its own sandbox
    /// (`workspace-write`), no approvals. The baseline of the benchmark.
    Native,
}

impl Mode {
    /// Engine identifier used by configuration and the session journal.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Orcharness => "orcharness",
            Mode::Native => "codex",
        }
    }
}

/// Launch, authentication and runtime settings for a Codex app-server.
#[derive(Debug, Clone)]
pub struct CodexConfig {
    /// Program and leading args; `["codex"]` normally, a fake server in tests.
    pub program: Vec<OsString>,
    /// Directory used as `CODEX_HOME` for the managed account and runtime configuration.
    pub codex_home: PathBuf,
    /// `keyring` (default on macOS), `file` (Linux, Windows), `auto` or `ephemeral`; `None` keeps Codex's setting.
    pub credentials_store: Option<String>,
    /// `Orcharness` also applies DISABLED_FEATURES. Web search is off in both modes.
    pub mode: Mode,
    /// Ask for raw Responses items and journal every unhandled notification
    /// (`engine.codex.trace`): shows the code the model runs in Code Mode.
    pub trace: bool,
    /// Operator note appended to the harness instructions (use-case specific).
    pub extra_instructions: Option<String>,
    /// The project rules orcharness read for the task (`Task::rules`), orcharness mode only.
    pub rules: Option<String>,
    /// Kernel helpers announced to the model (orcharness mode), from the flags.
    pub capabilities: orcharness_kernel_core::engine::Capabilities,
    /// Explicit model identifier; absent uses the provider's default.
    pub model: Option<String>,
    /// `model_reasoning_effort` (low … max); `None` keeps the model's default.
    pub reasoning_effort: Option<String>,
    /// Time budget for startup and app-server requests outside the main turn.
    pub request_timeout: Duration,
    /// Flag `engine.sandbox`: app-server itself runs under Seatbelt (orcharness mode
    /// only; native Codex starts its own sandbox, which cannot be nested).
    pub sandbox: Option<EngineSandbox>,
    /// Home of the Codex CLI, whose login serves when `codex_home` has none.
    pub cli_home: Option<PathBuf>,
    /// A ChatGPT access token handed over without its refresh token (the bench's
    /// `--codex-login-file`): borrowed like the CLI's login, before it and in its
    /// place, and never renewed. Once expired, the session fails ([`auth::GIVEN_LOGIN_EXPIRED`]).
    pub given_login: Option<auth::CliLogin>,
    /// The versions orcharness mode accepts from `initialize`: [`CODEX_VERSION`] alone in
    /// [`Self::isolated`]. The app (orcharness-kernel-host, DEV-ESC-82), the CLI and the bench
    /// ([`Self::on_machine`]) set the version of the program they chose, the
    /// machine's latest when orcharness runs it: a program replaced before its start is refused.
    pub accepted_versions: Vec<String>,
    /// The API key of an instance billed to the API ([`API_KEY_ENV`] only), set last,
    /// after every inherited `OPENAI*`/`CODEX_*` is removed and
    /// [`orcharness_kernel_core::engine_env::withhold`]: the host resolves it from its vault. Never
    /// beside the CLI's login. `Debug` shows its name only.
    pub secret_env: orcharness_kernel_core::engine_env::SecretEnv,
    /// A provider other than OpenAI's API, set by orcharness in `config.toml` of
    /// `codex_home` (an instance's own home), its key in [`OPENROUTER_KEY_ENV`].
    pub gateway: Option<Gateway>,
}

/// The only variable [`CodexConfig::secret_env`] may set: never a token, never a base URL.
pub const API_KEY_ENV: &str = "OPENAI_API_KEY";

/// A model provider Codex reaches instead of OpenAI, as its documentation sets Codex
/// up for it. Never an address a user or a file gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    /// <https://openrouter.ai/docs/cookbook/coding-agents/codex-cli.md>
    OpenRouter,
}

/// The variable Codex reads OpenRouter's key from (`env_key`): never in `config.toml`.
pub const OPENROUTER_KEY_ENV: &str = "OPENROUTER_API_KEY";
/// OpenRouter's OpenAI-compatible address.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";

impl Gateway {
    /// `config.toml` of the instance's home: the provider and where its key is read,
    /// never the key. `env_key` rather than an `auth` command, which would run a shell.
    pub fn config_toml(self) -> String {
        match self {
            Self::OpenRouter => format!(
                "# Written by orcharness at each start of Codex for this instance.\n\
                 model_provider = \"openrouter\"\n\
                 \n\
                 [model_providers.openrouter]\n\
                 name = \"openrouter\"\n\
                 base_url = \"{OPENROUTER_BASE_URL}\"\n\
                 env_key = \"{OPENROUTER_KEY_ENV}\"\n\
                 wire_api = \"responses\"\n"
            ),
        }
    }

    fn key_env(self) -> &'static str {
        match self {
            Self::OpenRouter => OPENROUTER_KEY_ENV,
        }
    }
}

/// Kept from orcharness's environment although it starts with `CODEX_`: which certificate
/// authorities to trust (a company proxy), no identity and no home.
const KEPT_CODEX_VARS: &[&str] = &["CODEX_CA_CERTIFICATE"];

/// Removes from `command` what orcharness's own environment would hand Codex as an
/// identity or a home: `OPENAI*` (key, base URL, organization) and `CODEX_*` (its home,
/// `CODEX_API_KEY`, `CODEX_ACCESS_TOKEN`, URL overrides…). An instance's identity is
/// its home or its declared secret, never one inherited by the app.
pub(crate) fn withhold_inherited_identity(command: &mut Command) {
    for (key, _) in std::env::vars_os() {
        let Some(key) = key.to_str() else { continue };
        let codex = key.starts_with("CODEX_") && !KEPT_CODEX_VARS.contains(&key);
        if key.starts_with("OPENAI") || key.starts_with("OPENROUTER") || codex {
            command.env_remove(key);
        }
    }
}

/// The file a Codex package carries at its root, beside `bin/codex` and the folders it
/// runs from (`codex-path`, `codex-resources` with its `bwrap`): orcharness's copy
/// (`runtime/codex/<version>`) and the standalone installer's releases alike.
const PACKAGE_MANIFEST: &str = "codex-package.json";

/// What of a native Codex its profile reads, two cases only: its whole package when it
/// is one (its root holds [`PACKAGE_MANIFEST`]), else the one regular file its path
/// resolves to (`~/.local/bin/codex`, `C:\Tools\codex.exe`). A lone binary gets nothing
/// beside it, a companion file included, and never the folder above, which may hold
/// anything (the data, a home, a drive): a package install is the way to have its
/// companions.
fn native_install(binary: &Path) -> PathBuf {
    match package_root(binary) {
        Some(root) => root.to_path_buf(),
        None => orcharness_kernel_platform::canonicalize(binary).unwrap_or_else(|_| binary.into()),
    }
}

/// The root of the Codex package whose `bin/codex` is `binary`: it holds [`PACKAGE_MANIFEST`].
fn package_root(binary: &Path) -> Option<&Path> {
    binary
        .parent()
        .filter(|bin| bin.file_name().is_some_and(|name| name == "bin"))
        .and_then(Path::parent)
        .filter(|root| root.join(PACKAGE_MANIFEST).is_file())
}

/// What the engine profile of `binary` reads ([`native_install`]), unless it is a
/// script: npm's `bin/codex.js`, whose profile adds its interpreter and the
/// `node_modules` tree that holds its native binary, or pnpm's shim
/// (`$PNPM_HOME/bin/codex`), whose folder is no release. A native Codex inside a
/// `node_modules` is read whole when it is a package (its `vendor/<target>`), else
/// as its own file: never the tree around it.
fn engine_install(binary: &Path) -> PathBuf {
    if orcharness_kernel_sandbox::is_script(binary) {
        binary.to_path_buf()
    } else {
        native_install(binary)
    }
}

/// The engine profile of `binary`, on its [`engine_install`] (`releases/<version>`: the
/// release holds codex-code-mode-host too): a native Codex reads its install and
/// nothing a package manager put around it (`program_support`'s `node_modules`), which
/// only a launcher script needs.
fn engine_profile(
    sandbox: &orcharness_kernel_sandbox::EngineSandbox,
    binary: &Path,
    writable: &[PathBuf],
) -> orcharness_kernel_sandbox::SandboxProfile {
    let install = engine_install(binary);
    if orcharness_kernel_sandbox::is_script(binary) {
        sandbox.profile(&install, writable)
    } else {
        sandbox.native_profile(&install, writable)
    }
}

/// Serialize refresh across the CLI driver and the daemon, including a second
/// session whose request was already on the way when the first token rotated.
fn renew_once(
    home: &Path,
    previous: &auth::CliLogin,
    timeout: Duration,
    renew: impl FnOnce() -> Result<(), ClientError>,
) -> Result<auth::CliLogin, ClientError> {
    let setup = |text: &str| ClientError::Setup(std::io::Error::other(text.to_owned()));
    // Lock the folder, not auth.json: Codex replaces that file by rename.
    #[cfg(unix)]
    let lock = std::fs::File::open(home).map_err(ClientError::Setup)?;
    // Windows cannot lock a directory handle. One per-user gate protects all
    // local CLI homes without writing a file inside the user's Codex settings.
    #[cfg(windows)]
    let lock = {
        let parent = PathBuf::from(
            std::env::var_os("LOCALAPPDATA")
                .ok_or_else(|| setup("no local data directory for Codex refresh"))?,
        )
        .join("orcharness");
        orcharness_kernel_platform::private_dir(&parent).map_err(ClientError::Setup)?;
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(parent.join("codex-refresh.lock"))
            .map_err(ClientError::Setup)?
    };
    let start = Instant::now();
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < timeout => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(std::fs::TryLockError::WouldBlock) => {
                return Err(setup("Codex sign-in refresh busy"))
            }
            Err(std::fs::TryLockError::Error(error)) => return Err(ClientError::Setup(error)),
        }
    }
    let read = || {
        let login =
            auth::read_cli_login(home).ok_or_else(|| setup("Codex CLI login unreadable"))?;
        if login.account_id != previous.account_id {
            return Err(setup("Codex account changed: start a new session"));
        }
        Ok(login)
    };
    let current = read()?;
    if current != *previous && !current.expires_within(Duration::ZERO) {
        return Ok(current);
    }
    renew()?;
    let renewed = read()?;
    if renewed.expires_within(Duration::ZERO) {
        return Err(setup("Codex CLI login expired: sign in again"));
    }
    Ok(renewed)
}

impl CodexConfig {
    /// [`Self::isolated`] on the Codex [`choose_program`] chooses with `manifest` (the one
    /// the app would use, read offline), at its version only: the CLI and the bench, which
    /// then journal the choice (`engine.codex.program`).
    pub fn on_machine(data_dir: &std::path::Path, manifest: &Manifest) -> (Self, ProgramChoice) {
        let choice = choose_program(data_dir, manifest);
        let mut config = Self::isolated(data_dir);
        config.program = vec![choice.program.clone().into_os_string()];
        config.accepted_versions = choice.accepted.clone();
        (config, choice)
    }

    /// The pinned Codex ([`default_program`], or `ORCHARNESS_KERNEL_CODEX`), accepted at
    /// [`CODEX_VERSION`] alone: what the contract tests validate by default, and the base
    /// whose program orcharness-kernel-host and [`Self::on_machine`] replace with their choice.
    pub fn isolated(data_dir: &std::path::Path) -> Self {
        let program = std::env::var_os("ORCHARNESS_KERNEL_CODEX")
            .unwrap_or_else(|| prefer_installed(default_program(), data_dir));
        Self {
            program: vec![program],
            codex_home: data_dir.join("codex-home"),
            // Neither an AppContainer (Credential Manager) nor the Linux engine profile
            // (no D-Bus session bus, no Secret Service) reaches the system keyring: there
            // the login stays in the account directory, private to the user.
            credentials_store: Some(
                if cfg!(any(windows, target_os = "linux")) {
                    "file"
                } else {
                    "keyring"
                }
                .into(),
            ),
            mode: Mode::Orcharness,
            trace: false,
            extra_instructions: None,
            rules: None,
            capabilities: Default::default(),
            model: None,
            reasoning_effort: None,
            request_timeout: Duration::from_secs(30),
            sandbox: None,
            cli_home: None,
            given_login: None,
            accepted_versions: vec![CODEX_VERSION.to_owned()],
            secret_env: Default::default(),
            gateway: None,
        }
    }

    /// Whether orcharness mode drives this version of Codex ([`Self::accepted_versions`]).
    pub fn accepts(&self, version: Option<&str>) -> bool {
        version.is_some_and(|version| self.accepted_versions.iter().any(|v| v == version))
    }

    /// Falls back on the login of the Codex CLI: one sign-in for both, which
    /// survives the loss of the data directory.
    pub fn with_cli_login(mut self) -> Self {
        self.cli_home = auth::cli_home();
        self
    }

    /// Only the short-lived sign-in helper uses the file-backed account home.
    /// A turn has an independent writable directory and an in-memory login.
    pub(crate) fn for_turn(mut self) -> std::io::Result<Self> {
        if self.mode != Mode::Orcharness
            || self.credentials_store.as_deref() != Some("file")
            || self.gateway.is_some()
            || !self.secret_env.is_empty()
            || self.given_login.is_some()
        {
            return Ok(self);
        }
        let auth_file = self.codex_home.join("auth.json");
        if auth_file.try_exists()? {
            if !auth_file.symlink_metadata()?.is_file() {
                return Err(std::io::Error::other(
                    "Codex credentials must be a regular file",
                ));
            }
            if auth::read_cli_login(&self.codex_home).is_none() {
                return Err(std::io::Error::other(
                    "Codex account unreadable: sign in again",
                ));
            }
            self.cli_home = Some(self.codex_home.clone());
        }
        if self.cli_home.is_some() {
            let runtime = self.codex_home.join("engine");
            if runtime.is_symlink() {
                return Err(std::io::Error::other(
                    "Codex runtime directory cannot be a link",
                ));
            }
            self.codex_home = runtime;
            self.credentials_store = Some("ephemeral".into());
        }
        Ok(self)
    }

    /// `codex --version`; `ClientError::Spawn` when Codex is not there.
    pub fn installed_version(&self) -> Result<Option<String>, ClientError> {
        let (program, leading) = self
            .program
            .split_first()
            .ok_or_else(|| ClientError::Setup(std::io::Error::other("empty codex program")))?;
        let mut command = Command::new(program);
        command.args(leading).arg("--version");
        let output = run_bounded(command, self.request_timeout).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                ClientError::Spawn(e)
            } else {
                ClientError::Setup(e)
            }
        })?;
        Ok(String::from_utf8_lossy(&output)
            .split_whitespace()
            .last()
            .map(str::to_owned))
    }

    /// The CLI's login, renewed by the CLI first if it is about to expire.
    fn cli_login(&self) -> Option<auth::CliLogin> {
        let login = auth::read_cli_login(self.cli_home.as_deref()?)?;
        if login.expires_within(Duration::from_secs(5 * 60)) {
            return self.renew_for(&login).ok();
        }
        Some(login)
    }

    /// Asks Codex, outside the sandbox and in the CLI's own home, to refresh
    /// its login: a single-use refresh token must have a single user.
    pub fn renew_cli_login(&self) -> Result<auth::CliLogin, ClientError> {
        let login = self
            .cli_home
            .as_deref()
            .and_then(auth::read_cli_login)
            .ok_or_else(|| ClientError::Setup(std::io::Error::other("no CLI login to renew")))?;
        self.renew_for(&login)
    }

    pub(crate) fn renew_for(
        &self,
        previous: &auth::CliLogin,
    ) -> Result<auth::CliLogin, ClientError> {
        let setup = |text: &str| ClientError::Setup(std::io::Error::other(text.to_owned()));
        if self.given_login.is_some() {
            return Err(setup(auth::GIVEN_LOGIN_EXPIRED));
        }
        let home = self
            .cli_home
            .as_deref()
            .ok_or_else(|| setup("no CLI login to renew"))?;
        renew_once(home, previous, self.request_timeout, || {
            self.refresh_with_codex(home)
        })
    }

    fn refresh_with_codex(&self, home: &Path) -> Result<(), ClientError> {
        let (program, leading) = self
            .program
            .split_first()
            .ok_or_else(|| ClientError::Setup(std::io::Error::other("empty Codex program")))?;
        let mut command = Command::new(program);
        command
            .args(leading)
            .args(["app-server", "-c", "check_for_update_on_startup=false"]);
        if self.credentials_store.as_deref() == Some("ephemeral")
            && self.codex_home.parent() == Some(home)
        {
            command.args(["-c", "cli_auth_credentials_store=\"file\""]);
        }
        withhold_inherited_identity(&mut command);
        command.env("CODEX_HOME", home);
        orcharness_kernel_core::engine_env::withhold(&mut command);
        let mut server = AppServer::spawn(command)?;
        self.initialize(&mut server)?;
        server.request(
            "account/read",
            json!({ "refreshToken": true }),
            self.request_timeout,
        )?;
        Ok(())
    }

    /// `codex <subcommand…>` with this CODEX_HOME (0700), without configuration flags.
    pub(crate) fn base_command(&self, subcommand: &[&str]) -> std::io::Result<Command> {
        self.base_command_excluding(subcommand, None)
    }

    fn base_command_excluding(
        &self,
        subcommand: &[&str],
        excluded: Option<&Path>,
    ) -> std::io::Result<Command> {
        std::fs::create_dir_all(&self.codex_home)?;
        orcharness_kernel_platform::restrict_dir(&self.codex_home)?;
        let (program, leading) = self
            .program
            .split_first()
            .ok_or_else(|| std::io::Error::other("programme codex vide"))?;
        let mut args: Vec<OsString> = leading.to_vec();
        args.extend(subcommand.iter().map(OsString::from));
        let mut command = match (&self.sandbox, self.mode) {
            (Some(sandbox), Mode::Orcharness) => {
                let binary =
                    orcharness_kernel_sandbox::resolve_program(program).ok_or_else(|| {
                        std::io::Error::other(format!("codex not found: {program:?}"))
                    })?;
                let tmp = self.codex_home.join("tmp");
                std::fs::create_dir_all(&tmp)?;
                let mut profile =
                    engine_profile(sandbox, &binary, std::slice::from_ref(&self.codex_home));
                profile.denied.extend(excluded.map(Path::to_path_buf));
                let mut command = orcharness_kernel_sandbox::command(&binary, &args, &profile)
                    .map_err(std::io::Error::other)?;
                // The inherited directory (a repo, a home) is not readable here.
                orcharness_kernel_sandbox::set_home(&mut command, &self.codex_home, &tmp);
                command.env("TMPDIR", tmp).current_dir(&self.codex_home);
                command
            }
            _ => {
                let mut command = Command::new(program);
                command.args(&args);
                command
            }
        };
        withhold_inherited_identity(&mut command);
        command.env("CODEX_HOME", &self.codex_home);
        // npm's `codex` is a Node script: nothing of orcharness's environment loads code into it.
        orcharness_kernel_core::engine_env::withhold(&mut command);
        if self.mode == Mode::Orcharness {
            // npm's `codex` needs `node` from the login shell's PATH, which an app
            // started from the desktop does not inherit (as for Claude Code).
            command.env("PATH", orcharness_kernel_platform::shell_path::login_path());
        }
        // Last: nothing above removes or replaces it.
        if let Some(gateway) = self.gateway {
            // Its key, and only its key, in the instance's own home.
            if self.cli_home.is_some() || self.secret_env.names() != [gateway.key_env()] {
                return Err(std::io::Error::other(
                    "a Codex provider other than OpenAI takes its key, and nothing else",
                ));
            }
            std::fs::create_dir_all(&self.codex_home)?;
            write_private(
                &self.codex_home.join("config.toml"),
                gateway.config_toml().as_bytes(),
            )?;
            self.secret_env
                .apply(&mut command, &[gateway.key_env()])
                .map_err(std::io::Error::other)?;
        } else if !self.secret_env.is_empty() {
            if self.cli_home.is_some() {
                return Err(std::io::Error::other(
                    "an API key does not go with the Codex CLI login",
                ));
            }
            self.secret_env
                .apply(&mut command, &[API_KEY_ENV])
                .map_err(std::io::Error::other)?;
        }
        Ok(command)
    }

    /// Builds the configured app-server command, applying the engine sandbox when enabled.
    pub fn command(&self) -> std::io::Result<Command> {
        self.app_server_command(None)
    }

    fn app_server_command(&self, search: Option<&WebSearchSandbox>) -> std::io::Result<Command> {
        let excluded = search.map(|scope| scope.worktree.as_path());
        let mut command = self.base_command_excluding(&["app-server"], excluded)?;
        let search_catalog = search.map(|scope| scope.cwd.join(MODEL_CATALOG_FILE));
        command.args(self.app_server_overrides(
            search_catalog.as_deref(),
            search.is_some_and(|scope| scope.allow_web_search),
        )?);
        if let Some(search) = search {
            command.current_dir(&search.cwd);
        }
        Ok(command)
    }

    /// Whether the thread keeps the provider's hosted search ([`Capabilities::native_search`]);
    /// a gateway has none.
    ///
    /// [`Capabilities::native_search`]: orcharness_kernel_core::engine::Capabilities::native_search
    pub(crate) fn native_search(&self) -> bool {
        self.mode == Mode::Orcharness && self.capabilities.native_search && self.gateway.is_none()
    }

    /// Configuration flags of app-server, shared with `codex debug prompt-input`
    /// in the contract test. Orcharness mode writes the model catalog first.
    pub fn overrides(&self) -> std::io::Result<Vec<OsString>> {
        self.app_server_overrides(None, false)
    }

    fn app_server_overrides(
        &self,
        search_catalog: Option<&Path>,
        allow_web_search: bool,
    ) -> std::io::Result<Vec<OsString>> {
        let mut args: Vec<OsString> = Vec::new();
        let mut config = |value: String| args.extend(["-c".into(), value.into()]);
        if let Some(store) = &self.credentials_store {
            config(format!("cli_auth_credentials_store=\"{store}\""));
        }
        let native_search = search_catalog.is_none() && self.native_search();
        let web_search = match allow_web_search || native_search {
            true => "live",
            false => "disabled",
        };
        config(format!("web_search=\"{web_search}\""));
        if search_catalog.is_some() {
            config("sandbox_mode=\"read-only\"".into());
            config("approval_policy=\"never\"".into());
            config("agents.enabled=false".into());
        }
        if let Some(effort) = &self.reasoning_effort {
            config(format!("model_reasoning_effort=\"{effort}\""));
        }
        // No update behind orcharness's back; the engine's version check enforces the pin.
        config("check_for_update_on_startup=false".into());
        if self.mode == Mode::Orcharness {
            let catalog = match search_catalog {
                Some(path) => path.to_path_buf(),
                None => self.write_model_catalog()?,
            };
            let catalog = catalog
                .to_str()
                .ok_or_else(|| std::io::Error::other("catalog path not UTF-8"))?;
            // A JSON string is a valid TOML basic string.
            config(format!("model_catalog_json={}", json!(catalog)));
            for feature in DISABLED_FEATURES {
                args.extend(["--disable".into(), (*feature).into()]);
            }
            if search_catalog.is_some() {
                for feature in ["code_mode_host", "standalone_web_search"] {
                    args.extend(["--disable".into(), feature.into()]);
                }
            }
            // The project's AGENTS.md come from orcharness, the same for every engine
            // (`CodexConfig::rules`): Codex reads none itself. Checked by the
            // contract test with `debug prompt-input`.
            args.extend(["-c".into(), "project_doc_max_bytes=0".into()]);
        }
        Ok(args)
    }

    /// Spawns app-server and completes the `initialize` handshake.
    pub fn connect(&self) -> Result<AppServer, ClientError> {
        self.connect_versioned().map(|(server, _)| server)
    }

    /// Same as `connect`, plus the Codex version announced by `initialize`.
    pub fn connect_versioned(&self) -> Result<(AppServer, Option<String>), ClientError> {
        let (mut server, version) = self.start_app_server(None, None, None)?;
        self.borrow_cli_login(&mut server)?;
        Ok((server, version))
    }

    pub(crate) fn start_app_server(
        &self,
        deadline: Option<&AgentDeadline>,
        search: Option<&WebSearchSandbox>,
        mcp_override: Option<&str>,
    ) -> Result<(AppServer, Option<String>), ClientError> {
        let mut command = self
            .app_server_command(search)
            .map_err(ClientError::Setup)?;
        if let Some(deadline) = deadline {
            deadline.remaining().map_err(ClientError::Control)?;
        }
        if let Some(mcp_override) = mcp_override {
            command.args(["-c", mcp_override]);
        }
        let mut server = AppServer::spawn(command)?;
        if let Some(deadline) = deadline {
            server.set_deadline(deadline.clone())?;
        }
        let version = self.initialize(&mut server)?;
        Ok((server, version))
    }

    /// The home's own login first: the CLI's is read, and renewed by the CLI, only when
    /// the home has none.
    pub(crate) fn borrow_cli_login(&self, server: &mut AppServer) -> Result<(), ClientError> {
        if let Some(login) = &self.given_login {
            if login.expires_within(Duration::ZERO) {
                return Err(ClientError::Setup(std::io::Error::other(
                    auth::GIVEN_LOGIN_EXPIRED,
                )));
            }
            return auth::borrow_cli_login(server, login);
        }
        if self.cli_home.is_none() || auth::account(server)?.kind.is_some() {
            return Ok(());
        }
        if let Some(login) = self.cli_login() {
            auth::borrow_cli_login(server, &login)?;
        }
        Ok(())
    }

    /// Whether the CLI's login can run a session, as a start would find it: a ChatGPT
    /// login in its `auth.json`, renewed first by the CLI when about to expire.
    pub fn cli_login_usable(&self) -> bool {
        self.cli_login().is_some()
    }

    /// The handshake; returns the version Codex announces.
    fn initialize(&self, server: &mut AppServer) -> Result<Option<String>, ClientError> {
        let result = server.request(
            "initialize",
            json!({
                "clientInfo": { "name": "orcharness", "title": "orcharness", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": {
                    // Required by turn/start.collaborationMode, including Plan mode.
                    "experimentalApi": true,
                    "optOutNotificationMethods": ["remoteControl/status/changed", "skills/changed", "app/list/updated"],
                },
            }),
            self.request_timeout,
        )?;
        server.notify("initialized", serde_json::Value::Null)?;
        Ok(result
            .get("userAgent")
            .and_then(Value::as_str)
            .and_then(version_from_user_agent))
    }
}

/// Runs a short Codex command; kills it at the deadline.
pub(crate) fn run_bounded(mut command: Command, timeout: Duration) -> std::io::Result<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdout = child.stdout.take().expect("stdout piped");
    let mut stderr = child.stderr.take().expect("stderr piped");
    let out = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).map(|_| bytes)
    });
    let err = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stderr.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::other(format!(
                "codex debug models: timed out after {} s",
                timeout.as_secs()
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let stdout = out
        .join()
        .map_err(|_| std::io::Error::other("reading codex cut off"))??;
    if !status.success() {
        let stderr = err.join().unwrap_or_default();
        return Err(std::io::Error::other(format!(
            "codex debug models failed ({status}): {}",
            stderr.trim()
        )));
    }
    Ok(stdout)
}

/// Atomic write, 0600; the temporary name is unique per call.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<PathBuf> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{n}.tmp", std::process::id()));
    let written = (|| {
        let mut file = orcharness_kernel_platform::private_file(
            std::fs::OpenOptions::new().write(true).create_new(true),
        )
        .open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map(|()| path.to_owned())
}

#[cfg(test)]
mod gateway_tests {
    use super::*;
    use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};

    /// OpenRouter as its documentation sets Codex up: the provider block in the
    /// instance's `config.toml`, the key in `OPENROUTER_API_KEY`, never in the file.
    #[test]
    fn a_rotated_login_is_refreshed_once_and_never_switches_account() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("auth.json");
        let write = |token: &str, id: &str| {
            std::fs::write(
                &path,
                json!({
                    "auth_mode":"chatgpt", "tokens":{"access_token":token,"account_id":id}
                })
                .to_string(),
            )
            .unwrap()
        };
        write("old", "first");
        let previous = auth::read_cli_login(dir.path()).unwrap();
        let both_ready = std::sync::Barrier::new(2);
        let passes = std::sync::atomic::AtomicUsize::new(0);
        let refresh = || {
            both_ready.wait();
            let result = renew_once(dir.path(), &previous, Duration::from_secs(5), || {
                passes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                write("renewed", "first");
                Ok(())
            })
            .unwrap();
            assert!(result.access_token == "renewed");
        };
        std::thread::scope(|scope| {
            scope.spawn(refresh);
            refresh();
        });
        assert_eq!(passes.into_inner(), 1);
        write("other", "second");
        let refused = renew_once(dir.path(), &previous, Duration::from_secs(1), || {
            panic!("wrong account")
        });
        assert!(refused.unwrap_err().to_string().contains("account changed"));
    }

    #[test]
    fn openrouter_is_set_in_the_home_and_its_key_only_in_the_environment() {
        std::env::set_var("OPENROUTER_API_KEY", "inherited-key");
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.program = vec!["codex".into()];
        config.codex_home = dir.path().join("instances/codex-or");
        config.gateway = Some(Gateway::OpenRouter);
        let key = |name: &str| {
            SecretEnv::new(vec![(
                name.into(),
                SecretValue::new("sk-or-v1-fake0123".into()),
            )])
        };
        config.secret_env = key(OPENROUTER_KEY_ENV);
        assert!(!format!("{config:?}").contains("sk-or"));
        let command = config.base_command(&["app-server"]).unwrap();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(
            env(OPENROUTER_KEY_ENV).as_deref(),
            Some("sk-or-v1-fake0123")
        );
        assert_eq!(env(API_KEY_ENV), None);
        let written = std::fs::read_to_string(config.codex_home.join("config.toml")).unwrap();
        assert_eq!(
            written,
            "# Written by orcharness at each start of Codex for this instance.\n\
             model_provider = \"openrouter\"\n\n\
             [model_providers.openrouter]\n\
             name = \"openrouter\"\n\
             base_url = \"https://openrouter.ai/api/v1\"\n\
             env_key = \"OPENROUTER_API_KEY\"\n\
             wire_api = \"responses\"\n"
        );
        assert!(!written.contains("sk-or"));
        // Its key only: not OpenAI's, not none, never beside the CLI's login.
        config.secret_env = key(API_KEY_ENV);
        assert!(config.base_command(&["app-server"]).is_err());
        config.secret_env = SecretEnv::default();
        assert!(config.base_command(&["app-server"]).is_err());
        config.secret_env = key(OPENROUTER_KEY_ENV);
        config.cli_home = Some(dir.path().join("cli"));
        assert!(config.base_command(&["app-server"]).is_err());
        // Without the gateway, its variable is refused.
        config.cli_home = None;
        config.gateway = None;
        assert!(config.base_command(&["app-server"]).is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Withheld from the engine (DEV-ESC-97): the variable is removed, not passed.
    fn withheld(command: &std::process::Command, name: &str) -> bool {
        command.get_envs().any(|(k, v)| k == name && v.is_none())
    }

    #[test]
    fn codex_never_gets_what_loads_code_into_node() {
        std::env::set_var("NODE_PATH", "/outside/node_modules");
        let dir = tempfile::tempdir().unwrap();
        let config = CodexConfig::isolated(dir.path());
        assert!(withheld(
            &config.base_command(&["app-server"]).unwrap(),
            "NODE_PATH"
        ));
    }

    /// An identity orcharness inherited never reaches Codex: neither a key, nor a token,
    /// nor a home of its own. Only the instance's home and declared key do.
    /// (`CODEX_HOME` is not set here: `auth::cli_home` reads it in other tests.)
    #[test]
    fn codex_never_inherits_an_identity_or_a_home() {
        for (name, value) in [
            ("OPENAI_API_KEY", "sk-inherited"),
            ("OPENAI_BASE_URL", "https://elsewhere.example"),
            ("CODEX_API_KEY", "k"),
            ("CODEX_ACCESS_TOKEN", "t"),
            ("CODEX_CA_CERTIFICATE", "/etc/ca.pem"),
        ] {
            std::env::set_var(name, value);
        }
        let dir = tempfile::tempdir().unwrap();
        let config = CodexConfig::isolated(dir.path());
        let command = config.base_command(&["app-server"]).unwrap();
        for name in [
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "CODEX_API_KEY",
            "CODEX_ACCESS_TOKEN",
        ] {
            assert!(withheld(&command, name), "{name} passed on");
        }
        let set = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .and_then(|(_, v)| v.map(ToOwned::to_owned))
        };
        assert_eq!(set("CODEX_HOME"), Some(config.codex_home.clone().into()));
        // A trust setting, not an identity: inherited as is.
        assert!(command.get_envs().all(|(k, _)| k != "CODEX_CA_CERTIFICATE"));

        // The declared key alone, set last; never beside the CLI's login.
        let mut keyed = CodexConfig::isolated(dir.path());
        keyed.secret_env = orcharness_kernel_core::engine_env::SecretEnv::new(vec![(
            API_KEY_ENV.into(),
            orcharness_kernel_core::engine_env::SecretValue::new("sk-instance-0123456789".into()),
        )]);
        let command = keyed.base_command(&["app-server"]).unwrap();
        let key = command.get_envs().find(|(k, _)| *k == API_KEY_ENV);
        assert_eq!(
            key.and_then(|(_, v)| v),
            Some(std::ffi::OsStr::new("sk-instance-0123456789"))
        );
        assert!(keyed
            .with_cli_login()
            .base_command(&["app-server"])
            .is_err());
    }

    /// Copies a native program that prints the file it is given to `to`, standing in for
    /// Codex: `grep` (`cat` may be a multi-call binary that goes by its name). `false`,
    /// the test skipped, without one. On macOS a copy of a system program is killed as it
    /// starts (since macOS 13 its launch constraints keep it on the system volume): the
    /// copy is signed ad hoc, as a program a user builds or installs is.
    #[cfg(unix)]
    fn native_stand_in(to: &Path) -> bool {
        if !Path::new("/usr/bin/grep").is_file() {
            orcharness_kernel_sandbox::testing::skip("no /usr/bin/grep to read under the profile");
            return false;
        }
        std::fs::copy("/usr/bin/grep", to).unwrap();
        if cfg!(target_os = "macos") {
            let signed = std::process::Command::new("/usr/bin/codesign")
                .args(["--force", "--sign", "-"])
                .arg(to)
                .output()
                .unwrap();
            assert!(signed.status.success(), "{signed:?}");
        }
        true
    }

    /// A native Codex straight in `~/.local/bin`, the data in `~/.local/share`: its
    /// profile reads that one file, never `~/.local` around the data (so it launches),
    /// nor a file beside it, a companion's name included, nor where a link there leads.
    #[cfg(unix)]
    #[test]
    fn a_lone_native_codex_reads_its_own_file_only() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let home = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let bin = home.join(".local/bin");
        let data = home.join(".local/share/orcharness");
        for folder in [&bin, &data] {
            std::fs::create_dir_all(folder).unwrap();
        }
        if !native_stand_in(&bin.join("codex")) {
            return;
        }
        std::fs::write(bin.join("real-host"), "host-ok").unwrap();
        std::os::unix::fs::symlink("real-host", bin.join("codex-code-mode-host")).unwrap();
        assert_eq!(native_install(&bin.join("codex")), bin.join("codex"));
        let mut config = CodexConfig::isolated(&data);
        config.program = vec![bin.join("codex").into_os_string()];
        // The temporary home stands for the user's: denied around what is granted.
        config.sandbox = Some(orcharness_kernel_sandbox::EngineSandbox {
            denied: vec![home.clone(), data.clone()],
            ..Default::default()
        });
        let read = |file: &Path| {
            config
                .base_command(&["-e", "", file.to_str().unwrap()])
                .unwrap()
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap()
        };
        // It launches and reads its own file; the companion, by any name, is not granted.
        assert!(read(&bin.join("codex")).status.success());
        for beside in ["codex-code-mode-host", "real-host"] {
            let output = read(&bin.join(beside));
            assert!(!output.status.success(), "{beside}: {output:?}");
            assert!(!String::from_utf8_lossy(&output.stdout).contains("host-ok"));
        }
    }

    /// The installation grants no root by itself beyond the native binary, but a
    /// separately granted task directory stays readable if it is the same tree.
    #[test]
    fn a_native_codex_keeps_a_package_root_also_granted_by_the_task() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path())
            .unwrap()
            .join("node_modules");
        let binary = root.join(".bin/codex");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"\x7fELF native").unwrap();
        let sandbox = EngineSandbox {
            readable: vec![root.clone()],
            ..EngineSandbox::default()
        };
        assert!(engine_profile(&sandbox, &binary, &[])
            .readable
            .contains(&root));
    }

    /// Only the package or lone binary is granted by a native installation.
    #[test]
    fn a_native_codex_inside_node_modules_reads_its_package_or_its_file_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let outer = root.join("node_modules");
        let package = outer.join("@openai/codex/vendor/x86_64-pc-windows-msvc");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join(PACKAGE_MANIFEST), "{}").unwrap();
        let binary = package.join("bin/codex");
        std::fs::write(&binary, b"\x7fELF native").unwrap();
        let lone = outer.join(".bin/codex");
        std::fs::create_dir_all(lone.parent().unwrap()).unwrap();
        std::fs::write(&lone, b"\x7fELF native").unwrap();
        // Exactly what the profile grants on top of the engine's home paths.
        let added = |binary: &Path| {
            let home = orcharness_kernel_sandbox::engine_home_paths();
            let sandbox = orcharness_kernel_sandbox::EngineSandbox::default();
            let mut readable = engine_profile(&sandbox, binary, &[]).readable;
            readable.retain(|root| !home.contains(root));
            readable
        };
        assert_eq!(added(&binary), [package]);
        assert_eq!(added(&lone), [lone]);
    }

    /// A Codex package (orcharness's copy in `runtime/codex/<version>`, its manifest
    /// at the root) is read whole: launched under the engine profile, it reads a file of
    /// its `codex-resources`, outside `bin`.
    #[cfg(unix)]
    #[test]
    fn a_codex_package_reads_its_resources_under_the_engine_profile() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_sandbox::unwrapped()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = orcharness_kernel_platform::canonicalize(dir.path())
            .unwrap()
            .join("data");
        let package = data.join("runtime/codex/0.164.0-x");
        for folder in [package.join("bin"), package.join("codex-resources")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(package.join(PACKAGE_MANIFEST), "{}").unwrap();
        std::fs::write(package.join("codex-resources/bwrap"), "bwrap-ok").unwrap();
        if !native_stand_in(&package.join("bin/codex")) {
            return;
        }
        let mut config = CodexConfig::isolated(&data);
        config.program = vec![package.join("bin/codex").into_os_string()];
        config.sandbox = Some(orcharness_kernel_sandbox::EngineSandbox::default());
        let resource = package.join("codex-resources/bwrap");
        let output = config
            .base_command(&["-e", "", resource.to_str().unwrap()])
            .unwrap()
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "bwrap-ok");
    }

    #[test]
    fn a_missing_codex_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.program = vec![dir.path().join("nope").into()];
        assert!(matches!(
            config.installed_version(),
            Err(ClientError::Spawn(_))
        ));
    }

    /// The sandboxed app-server reaches no system keyring on Linux (no D-Bus session bus)
    /// nor on Windows (AppContainer): its login is a file of the account's home there.
    #[test]
    fn the_login_is_stored_where_the_sandboxed_app_server_reaches_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.mode = Mode::Native;
        let expected = if cfg!(any(windows, target_os = "linux")) {
            "cli_auth_credentials_store=\"file\""
        } else {
            "cli_auth_credentials_store=\"keyring\""
        };
        assert!(
            config
                .overrides()
                .unwrap()
                .iter()
                .any(|arg| arg == expected),
            "{:?}",
            config.overrides()
        );
    }

    /// The CLI and the bench drive the validated version alone; the app sets the one it
    /// chose, a version its manifest supports.
    #[test]
    fn orcharness_kernel_mode_accepts_the_versions_it_is_given_only() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        assert!(config.accepts(Some(CODEX_VERSION)));
        assert!(!config.accepts(Some("0.165.0")) && !config.accepts(None));
        config.accepted_versions = vec!["0.165.0".into()];
        assert!(config.accepts(Some("0.165.0")) && !config.accepts(Some(CODEX_VERSION)));
    }

    #[test]
    fn the_reasoning_effort_is_passed_only_when_chosen() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = CodexConfig::isolated(dir.path());
        config.mode = Mode::Native;
        let effort = |config: &CodexConfig| {
            config
                .overrides()
                .unwrap()
                .iter()
                .filter_map(|a| {
                    a.to_str()?
                        .strip_prefix("model_reasoning_effort=")
                        .map(str::to_owned)
                })
                .collect::<Vec<_>>()
        };
        assert!(effort(&config).is_empty());
        config.reasoning_effort = Some("medium".into());
        assert_eq!(effort(&config), ["\"medium\""]);
    }
}
