//! Claude subscription through the official Claude Code CLI, the way t3code
//! does it: Claude Code keeps the login (`claude auth login`, OAuth in the
//! browser, tokens in the macOS keychain) and orcharness only drives it over
//! stream-json. orcharness never sees the tokens of its own accounts; of the CLI's
//! login it passes only the current access token, on Linux and Windows ([`accounts`]).
//!
//! Two transports reach that binary. In orcharness mode the default since 12/11/2026 is the
//! public Agent SDK through the `orcharness-kernel-claude-sdk` bridge ([`sdk`], flag `claude.sdk`),
//! which is what t3code, Synara and OpenCode use; with the flag off, and always for the
//! native and bypass modes, orcharness runs `claude -p` itself.
//!
//! The account is isolated with `CLAUDE_CONFIG_DIR` under the orcharness data dir
//! (not `HOME`, which would hide the keychain entry), one folder per account
//! ([`accounts`]); the CLI's own login is used without it on macOS, and under the engine
//! sandbox on Linux and Windows by its current access token alone. The child environment
//! drops every inherited `CLAUDE*`, `ANTHROPIC*` and `CMUX*` variable: an API
//! key or the parent Claude Code session must not leak into the engine.
//!
//! In orcharness mode Claude Code gets no built-in tool (`--tools ""`) and one MCP
//! server hosted by orcharness on the same stdio (`type: sdk`), so the model's
//! only tool is `run_code`, run in orcharness's kernel.
#![deny(missing_docs)]

pub mod accounts;
pub mod auth;
#[path = "../../../shared/claude_title.rs"]
mod claude_title;
mod context;
pub mod engine;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[path = "../../../shared/process_watch.rs"]
mod process_watch;
pub mod sdk;
pub mod stream;

#[cfg(all(test, unix))]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;

pub use orcharness_kernel_sandbox::EngineSandbox;

use orcharness_kernel_core::flags::{Flag, Flags};
use orcharness_kernel_core::permissions::Confinement;
use serde_json::json;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Name of the MCP server orcharness hosts; Claude calls the tool `mcp__kernel__run_code`.
/// Neutral on purpose (DEV-ESC-60): the model reads it in every tool name.
pub const MCP_SERVER: &str = "kernel";

/// The Claude Code version validated by the CLI and SDK contract tests in CI,
/// which installs this one; the test itself checks whatever version is installed.
/// The contract tests prefer it when the native installer kept it; orcharness itself
/// runs the machine's current version and offers to install the latest, so this
/// one is never required. Bump it after both suites pass.
pub const CLAUDE_VERSION: &str = "2.1.353";

/// The model-free suites that validate an installed Claude Code (`tests/contract.rs`,
/// `tests/sdk_contract.rs`), and the sources a local result of them holds for: orcharness-kernel-host
/// records and reads such results, the CLI reads them (`orcharness_kernel_core::compat::validation`),
/// with this one digest.
pub static CONTRACT: orcharness_kernel_core::compat::validation::Contract =
    orcharness_kernel_core::compat::validation::Contract::new(
        "orcharness-kernel-engine-claude",
        "contract",
        "ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION",
        &[
            orcharness_kernel_core::contract_source!("src/accounts.rs"),
            orcharness_kernel_core::contract_source!("src/auth.rs"),
            orcharness_kernel_core::contract_source!("src/context.rs"),
            orcharness_kernel_core::contract_source!("src/engine/account.rs"),
            orcharness_kernel_core::contract_source!("src/engine/adopt.rs"),
            orcharness_kernel_core::contract_source!("src/engine/catalog.rs"),
            orcharness_kernel_core::contract_source!("src/engine/control.rs"),
            orcharness_kernel_core::contract_source!("src/engine/events.rs"),
            orcharness_kernel_core::contract_source!("src/engine/input.rs"),
            orcharness_kernel_core::contract_source!("src/engine/mcp.rs"),
            orcharness_kernel_core::contract_source!("src/engine/mod.rs"),
            orcharness_kernel_core::contract_source!("src/engine/plan_preview.rs"),
            orcharness_kernel_core::contract_source!("src/engine/refusal.rs"),
            orcharness_kernel_core::contract_source!("src/engine/tests.rs"),
            orcharness_kernel_core::contract_source!("src/engine/usage.rs"),
            orcharness_kernel_core::contract_source!("src/lib.rs"),
            orcharness_kernel_core::contract_source!("src/stream.rs"),
            orcharness_kernel_core::contract_source!("src/sdk.rs"),
            orcharness_kernel_core::contract_source!("tests/sdk_contract.rs"),
            orcharness_kernel_core::contract_source!("tests/contract.rs"),
            orcharness_kernel_core::contract_source!("Cargo.toml"),
            (
                "bridge/cache.ts",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/src/cache.ts"
                )),
            ),
            (
                "bridge/kernel.ts",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/src/kernel.ts"
                )),
            ),
            (
                "bridge/main.ts",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/src/main.ts"
                )),
            ),
            (
                "bridge/permissions.ts",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/src/permissions.ts"
                )),
            ),
            (
                "bridge/protocol.ts",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/src/protocol.ts"
                )),
            ),
            (
                "bridge/package.json",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/package.json"
                )),
            ),
            (
                "bridge/bun.lock",
                include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../claude-sdk/bun.lock"
                )),
            ),
        ],
    )
    .with_additional_suites(&["sdk_contract"]);

/// Lifetime of Claude Code's prompt-cache writes (`CLAUDE_CODE_PROMPT_CACHE_TTL`).
/// A 5-minute write costs 1.25× the input price, a 1-hour write 2×; a read
/// costs the same. With a subscription Claude Code writes for 1 hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheTtl {
    /// Cheaper while requests follow within 5 minutes (unattended runs); a
    /// longer pause, a card left waiting for instance, writes the context again.
    FiveMinutes,
    /// Keeps cache entries for an hour when the selected transport supports that duration.
    OneHour,
}

impl CacheTtl {
    /// Parses the two durations accepted by the cache TTL setting.
    pub fn parse(value: &str) -> Result<Self, String> {
        match value {
            "5m" => Ok(Self::FiveMinutes),
            "1h" => Ok(Self::OneHour),
            other => Err(format!("unknown cache duration: {other} (5m or 1h)")),
        }
    }

    /// Spelling supplied to Claude Code for this cache duration.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FiveMinutes => "5m",
            Self::OneHour => "1h",
        }
    }
}

/// Which harness runs the model's actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// orcharness: no Claude Code tool, `run_code` in orcharness's kernel.
    Orcharness,
    /// Claude Code as shipped: its tools, its Bash sandbox, edits accepted,
    /// every other permission prompt denied. The baseline of the benchmark.
    Native,
    /// Native with `bypassPermissions`: no prompt at all, only Claude Code's
    /// sandbox stands, like Codex `approval never`. Only on explicit request.
    Bypass,
}

impl Mode {
    /// Engine identifier used by configuration and the session journal.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Orcharness => "orcharness-claude",
            Mode::Native => "claude",
            Mode::Bypass => "claude-bypass",
        }
    }
}

/// Settings of native mode: Claude Code's own sandbox for Bash (writes limited
/// to the working directory, no network allowed), the closest equivalent of
/// Codex `workspace-write` without approvals.
pub fn native_settings() -> serde_json::Value {
    json!({ "sandbox": { "enabled": true, "autoAllowBashIfSandboxed": true } })
}

/// Launch, authentication and session settings shared by the CLI and SDK transports.
#[derive(Debug, Clone)]
pub struct ClaudeConfig {
    /// The public Agent SDK bridge; absent keeps the historical CLI transport.
    pub sdk_bridge: Option<PathBuf>,
    /// Claude Code keeps the session in `config_dir` (without `--no-session-persistence`),
    /// so that a reopened task or a restarted engine goes on in it (`--resume`).
    pub persist_session: bool,
    /// Host-verified binding of a sandboxed CLI account to its managed session directory.
    #[doc(hidden)]
    pub cli_session_identity: Option<String>,
    /// The session to go on in (`--resume`, the SDK's `resume`).
    pub resume_session: Option<String>,
    /// The id of the new session (`--session-id`, the SDK's `sessionId`).
    pub requested_session: Option<String>,
    /// The file of the conversation the new session starts from (`--resume <file>
    /// --fork-session`): Claude Code reads it and writes in the session alone.
    pub fork_from: Option<PathBuf>,
    /// The task goes on in a conversation of the machine's own Claude Code ([`orcharness_kernel_core::conversation`]).
    /// On that login its sessions are kept too, beside the original, in the history the user's
    /// CLI keeps: the only ones orcharness leaves there, removed with their task.
    pub adopted: bool,
    /// orcharness compacts the context itself (`runtime.context`): Claude Code's own
    /// automatic compaction is off. Never only because the session is kept.
    pub harness_compaction: bool,
    /// Session-scoped preference for the native SDK or the runtime compactor.
    pub auto_compact: orcharness_kernel_core::engine::AutoCompact,
    /// Program and leading args; the Claude Code binary normally, a fake in tests.
    pub program: Vec<OsString>,
    /// Where Claude Code keeps this account: `CLAUDE_CONFIG_DIR`, or `~/.claude`
    /// for the CLI's own login, which runs without that variable.
    pub config_dir: PathBuf,
    /// The account of `config_dir`; see [`accounts`].
    pub account: accounts::AccountId,
    /// The default account's data directory, to fall back on the CLI's login while that
    /// account has none of its own ([`ClaudeConfig::on_cli_login`]); `None` otherwise.
    pub cli_fallback: Option<PathBuf>,
    /// Working and temporary folder of a sandboxed Claude Code: `config_dir`,
    /// except for the CLI's login, whose folder orcharness does not write.
    pub work_dir: PathBuf,
    /// Selects the external tool and approval policy for this session.
    pub mode: Mode,
    /// Operator note appended to the harness instructions (use-case specific).
    pub extra_instructions: Option<String>,
    /// The project rules orcharness read for the task (`Task::rules`), orcharness mode
    /// only: there Claude Code reads no `CLAUDE.md` (`--setting-sources=`, `--safe-mode`).
    pub rules: Option<String>,
    /// Kernel helpers announced to the model (orcharness mode), from the flags.
    pub capabilities: orcharness_kernel_core::engine::Capabilities,
    /// Explicit model identifier; absent uses Claude Code's default.
    pub model: Option<String>,
    /// `--effort` (low … max); `None` keeps Claude Code's choice.
    pub effort: Option<String>,
    /// `--fast-mode on`: an SDK session has none unless it asks.
    pub fast: bool,
    /// Claude Code's refusal fallback: on `stop_reason: refusal` it retries on
    /// another model and keeps it for the session. Off by default so that a
    /// run is answered by the model under test; a refusal then stays visible.
    /// On, it covers every refusal category ([`REFUSAL_CATCH_ALL_ENV`]).
    pub refusal_fallback: bool,
    /// Auto may use the SDK's default permission mode because the kernel is confined.
    pub auto_may_skip_classifier: bool,
    /// Startup handshake and auth commands.
    pub request_timeout: Duration,
    /// Longest silence of Claude Code while orcharness waits for the model (orcharness mode only,
    /// where every tool runs in the harness): past it, the request is taken for stalled,
    /// interrupted, and the turn continues. 300 s since 29/11/2026 (6 minutes before), the
    /// value pi 1.7.0 gives a model request without activity of its HTTP stream before it
    /// cuts and retries it (`httpIdleTimeoutMs`, `packages/coding-agent/docs/settings.md`).
    /// What the observations establish: on Terminal-Bench (22/11/2026) 27 silences of 7
    /// to 20 minutes produced almost nothing (the next request's input grew by 62 to 1163
    /// tokens): the API stream had stalled, which Claude Code resumes only after its own
    /// watchdog. No long silence of that run produced more than 9,400 tokens. Commit 94728aa
    /// brought the value down from 45 minutes on those observations. What they do not
    /// establish: nothing was measured between 5 and 6 minutes, and they show stalls, not an
    /// upper bound on a genuine long reasoning, which this cut could still interrupt. In this
    /// mode Claude Code is launched with `--include-partial-messages` (`agent_command`, and
    /// `kernel/claude-sdk/src/protocol.ts` for the bridge), so a reasoning whose text is shown
    /// streams `thinking_delta` frames (fake `reasoning_cut_with_marker`); with its text
    /// omitted, the fake (`reasoning_cut_once`) sends only the block's start and stop, and
    /// what a real Claude Code sends in between is not recorded here.
    /// It restarts from the prompt, a tool result sent back, and each foreground frame
    /// (`events::foreground_progress`: text, thinking, tool use; never a ping), and is not
    /// counted while a tool call waits on orcharness. At expiry the request is interrupted
    /// and, once Claude Code confirms, the turn continues (`Claude request stalled`, one of the
    /// continuations of `MAX_CONTINUED`, which stays 4: one Terminal-Bench turn met five
    /// stalled streams, so it is not aligned on pi's 3 retries); unconfirmed, the turn fails.
    /// The turn timeout takes precedence. Set on this field; the host and the CLI keep 300 s.
    /// Once the prompt was accepted, a requested stop does not wait for it (`STOP_POLL`).
    pub stall_timeout: Duration,
    /// Flag `engine.sandbox`: Claude Code itself runs under Seatbelt (orcharness
    /// mode only; native mode starts its own Bash sandbox, which cannot be nested).
    pub sandbox: Option<EngineSandbox>,
    /// orcharness mode only; `None` keeps Claude Code's choice. Native Claude Code
    /// always keeps its own, the baseline of the benchmark.
    pub prompt_cache_ttl: Option<CacheTtl>,
    /// The API key of an instance billed to the API ([`API_KEY_ENV`] only), set last,
    /// after every inherited `ANTHROPIC*` is removed and [`orcharness_kernel_core::engine_env::withhold`]:
    /// the host resolves it from its vault. Never with the CLI's login. `Debug` shows
    /// its name only. The bench binary (feature `tbench`) also accepts the operator's
    /// OAuth token in `OAUTH_TOKEN_ENV` instead of the key, never both.
    pub secret_env: orcharness_kernel_core::engine_env::SecretEnv,
    /// A gateway reached instead of Anthropic's API, with the instance's key in
    /// [`AUTH_TOKEN_ENV`]: its address and model aliases are orcharness's constants.
    pub gateway: Option<Gateway>,
}

/// A gateway to Claude models other than Anthropic's API, as its documentation sets
/// Claude Code up for it. Never an address a user or a file gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gateway {
    /// <https://openrouter.ai/docs/guides/guides/claude-code-integration>
    OpenRouter,
}

/// The key of a gateway, sent as a bearer token; `ANTHROPIC_API_KEY` is then empty.
pub const AUTH_TOKEN_ENV: &str = "ANTHROPIC_AUTH_TOKEN";
/// OpenRouter's Anthropic-compatible address, without `/v1`.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api";

impl Gateway {
    /// What Claude Code gets besides the key: the gateway's address, an empty API key,
    /// and the gateway's names for the models Claude Code's aliases stand for.
    pub fn env(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::OpenRouter => &[
                ("ANTHROPIC_BASE_URL", OPENROUTER_BASE_URL),
                (API_KEY_ENV, ""),
                (
                    "ANTHROPIC_DEFAULT_OPUS_MODEL",
                    "~anthropic/claude-opus-latest[1m]",
                ),
                (
                    "ANTHROPIC_DEFAULT_SONNET_MODEL",
                    "~anthropic/claude-sonnet-latest[1m]",
                ),
                (
                    "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                    "~anthropic/claude-haiku-latest",
                ),
                (
                    "ANTHROPIC_DEFAULT_FABLE_MODEL",
                    "~anthropic/claude-fable-latest[1m]",
                ),
                (
                    "CLAUDE_CODE_SUBAGENT_MODEL",
                    "~anthropic/claude-sonnet-latest[1m]",
                ),
            ],
        }
    }
}

/// Where Claude Code reads its published model catalog from; orcharness names no address
/// there under an AppContainer ([`ClaudeConfig::base_command`], `docs/agents/windows.md`).
pub const PUBLISHED_CATALOG_ENV: &str = "CLAUDE_CODE_MODEL_CATALOG_URL";
/// Set (to anything) in the harness's own environment, Claude Code keeps its published
/// catalog under an AppContainer too: to measure the wait again with another version.
pub const PUBLISHED_CATALOG_KEPT_ENV: &str = "ORCHARNESS_KERNEL_CLAUDE_PUBLISHED_CATALOG";

/// The only variable [`ClaudeConfig::secret_env`] may set in a build for the user: never
/// an OAuth token of Claude Code (`CLAUDE_CODE_OAUTH_TOKEN`), never a base URL.
pub const API_KEY_ENV: &str = "ANTHROPIC_API_KEY";

/// Where a sandboxed Claude Code on the CLI's login gets that login's current access
/// token, on Linux and Windows ([`accounts::CLI_TOKEN_ONLY`]): read from the CLI's own
/// file at each start, never from [`ClaudeConfig::secret_env`], never kept by orcharness.
pub const CLI_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";
const CLI_ACCOUNT_CHANGED: &str =
    "The Claude CLI account changed. Restore the original sign-in or explicitly choose another account.";
/// The scopes of [`CLI_TOKEN_ENV`]'s login, space-separated, as Claude Code reads them.
pub const CLI_SCOPES_ENV: &str = "CLAUDE_CODE_OAUTH_SCOPES";
/// The plan of [`CLI_TOKEN_ENV`]'s login (`max`), as Claude Code reads it.
pub const CLI_SUBSCRIPTION_ENV: &str = "CLAUDE_CODE_SUBSCRIPTION_TYPE";
/// The rate-limit tier of [`CLI_TOKEN_ENV`]'s login, as Claude Code reads it.
pub const CLI_RATE_LIMIT_TIER_ENV: &str = "CLAUDE_CODE_RATE_LIMIT_TIER";

/// Bench binary only (feature `tbench`, `tools/bench/decisive/README.md`, G1): the Claude Code
/// OAuth token the operator made with `claude setup-token` and handed to the benchmark,
/// as Harbor's own `claude-code` agent takes it. The default build takes no such token
/// from a user or a vault: orcharness never collects a Claude token. Its only one is the
/// CLI's own current access token, read from the CLI's file ([`CLI_TOKEN_ENV`]).
#[cfg(feature = "tbench")]
pub const OAUTH_TOKEN_ENV: &str = "CLAUDE_CODE_OAUTH_TOKEN";

/// What [`ClaudeConfig::secret_env`] may set without a gateway.
#[cfg(not(feature = "tbench"))]
const CREDENTIAL_ENV: &[&str] = &[API_KEY_ENV];
#[cfg(feature = "tbench")]
const CREDENTIAL_ENV: &[&str] = &[API_KEY_ENV, OAUTH_TOKEN_ENV];

/// The Claude Code binary: the machine's current one, whatever its version, as the
/// user's own `claude` runs it (decision of 12/11/2026). `ORCHARNESS_KERNEL_CLAUDE`, then
/// `~/.local/bin/claude` (the native installer's link to its current version), then
/// `claude` along the PATH of the user's login shell, which an app started from the
/// desktop does not inherit (as T3 Code finds it). Shell wrappers found in the PATH
/// (cmux injects hooks and `--settings`) are skipped. The installer's `versions/`
/// folder is never looked into, not even last: `~/.local/bin/claude` is its pointer to
/// the current version, so a version file found there without it is one the user no
/// longer runs (the contract tests find `CLAUDE_VERSION` by [`native_installer_version`]).
pub fn default_program() -> OsString {
    machine_program(
        std::env::var_os("ORCHARNESS_KERNEL_CLAUDE"),
        orcharness_kernel_platform::home_dir().as_deref(),
        orcharness_kernel_platform::shell_path::login_path,
    )
    .map_or_else(|| "claude".into(), PathBuf::into_os_string)
}

/// [`default_program`] without the process environment; the login PATH is read only
/// when no earlier place has one.
fn machine_program(
    named: Option<OsString>,
    home: Option<&Path>,
    login_path: impl FnOnce() -> OsString,
) -> Option<PathBuf> {
    if let Some(program) = named {
        return Some(program.into());
    }
    let exe = std::env::consts::EXE_SUFFIX;
    home.map(|home| home.join(format!(".local/bin/claude{exe}")))
        .filter(|native| native.exists())
        .or_else(|| {
            orcharness_kernel_platform::shell_path::find_all("claude", &login_path())
                .into_iter()
                .find_map(|found| usable_program(&found))
        })
}

/// The file the native installer keeps for `version`
/// (`~/.local/share/claude/versions/<version>`), when it is there. For the contract
/// tests, which validate [`CLAUDE_VERSION`] by default: orcharness itself runs the
/// machine's current program ([`default_program`]), never this one by preference.
pub fn native_installer_version(version: &str) -> Option<PathBuf> {
    let exe = std::env::consts::EXE_SUFFIX;
    orcharness_kernel_platform::home_dir()
        .map(|home| {
            home.join(".local/share/claude/versions")
                .join(format!("{version}{exe}"))
        })
        .filter(|found| found.is_file())
}

/// A found `claude` orcharness can start: not a shell script wrapping the real one, and
/// on Windows an executable, an npm shim being followed to the one it starts. Also the
/// rule by which orcharness-kernel-host finds the `claude` of the machine to update (DEV-ESC-82).
pub fn usable_program(found: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        let extension = found.extension()?.to_ascii_lowercase();
        return match extension.to_str()? {
            "exe" => Some(found.to_path_buf()),
            "cmd" => orcharness_kernel_platform::shell_path::npm_shim_executable(found),
            _ => None,
        };
    }
    (!is_shell_wrapper(found)).then(|| found.to_path_buf())
}

/// A script run by a shell: cmux and others put one named `claude` first in the
/// PATH to add their hooks. npm's `claude` runs under `node` and stays usable.
fn is_shell_wrapper(path: &Path) -> bool {
    let mut head = [0u8; 128];
    let read = std::fs::File::open(path)
        .and_then(|mut f| std::io::Read::read(&mut f, &mut head))
        .unwrap_or(0);
    let head = String::from_utf8_lossy(&head[..read]);
    let Some(shebang) = head.strip_prefix("#!").and_then(|h| h.lines().next()) else {
        return false;
    };
    shebang
        .split(|c: char| c.is_whitespace() || c == '/')
        .any(|word| matches!(word, "sh" | "bash" | "zsh" | "dash" | "ksh" | "fish"))
}

/// A variable of Claude Code's, of Anthropic's or of cmux, whatever its case.
/// Claude Code routes a refused answer to a fallback model by refusal category: for
/// `claude-opus-5-5`, only `bio`, `cyber` and `frontier_llm` have a route (Claude Code 2.1.336,
/// read in its binary on 03/12/2026). Any other category, such as `reasoning_extraction` (both
/// refusals of the harness v2 bench, 03/12/2026), ends in `model_refusal_no_fallback` unless
/// this variable opens its catch-all route to the same fallback model. Set with
/// [`ClaudeConfig::refusal_fallback`] only; inherited `CLAUDE*` variables never reach Claude Code.
pub const REFUSAL_CATCH_ALL_ENV: &str = "CLAUDE_CODE_REFUSAL_FALLBACK_CATCH_ALL";

fn inherited_identity(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    ["CLAUDE", "ANTHROPIC", "CMUX"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// The secret values `command` carries in its environment (the CLI's access token, an
/// API key or a gateway's), to mask them in whatever its program writes back.
pub(crate) fn secret_values(
    command: &Command,
) -> Vec<orcharness_kernel_core::engine_env::SecretValue> {
    command
        .get_envs()
        // Whatever the case: on Windows a variable set over an inherited one of another
        // case keeps the inherited name.
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            [CLI_TOKEN_ENV, API_KEY_ENV, AUTH_TOKEN_ENV]
                .iter()
                .any(|secret| name.eq_ignore_ascii_case(secret))
        })
        .filter_map(|(_, value)| value?.to_str())
        .filter(|value| !value.is_empty())
        .map(|value| orcharness_kernel_core::engine_env::SecretValue::new(value.to_owned()))
        .collect()
}

/// Claude Code's own search, kept only for a sub-agent
/// ([`orcharness_kernel_core::engine::Capabilities::native_search`]).
pub(crate) const WEB_SEARCH: &str = "WebSearch";

impl ClaudeConfig {
    /// Whether the session keeps Claude Code's own search; a gateway has none.
    pub(crate) fn native_search(&self) -> bool {
        self.mode == Mode::Orcharness && self.capabilities.native_search && self.gateway.is_none()
    }

    /// The default account: `claude-home` in the data directory.
    pub fn isolated(data_dir: &Path) -> Self {
        let config_dir = data_dir.join("claude-home");
        Self {
            sdk_bridge: None,
            persist_session: false,
            cli_session_identity: None,
            resume_session: None,
            requested_session: None,
            fork_from: None,
            adopted: false,
            harness_compaction: false,
            auto_compact: Default::default(),
            program: vec![default_program()],
            work_dir: config_dir.clone(),
            config_dir,
            account: accounts::AccountId::default(),
            cli_fallback: Some(data_dir.to_path_buf()),
            mode: Mode::Orcharness,
            extra_instructions: None,
            rules: None,
            capabilities: Default::default(),
            model: None,
            effort: None,
            fast: false,
            refusal_fallback: false,
            auto_may_skip_classifier: false,
            request_timeout: Duration::from_secs(30),
            stall_timeout: Duration::from_secs(300),
            sandbox: None,
            prompt_cache_ttl: None,
            secret_env: Default::default(),
            gateway: None,
        }
    }

    /// Claude Code keeps its session on disk: asked for (`persist_session`, by the host or
    /// `runtime.context`). The borrowed login keeps sessions only with token-only confinement
    /// in an Orcharness-owned directory scoped to the verified CLI identity.
    pub fn keeps_sessions(&self) -> bool {
        self.persist_session
            && (!self.account.is_cli()
                || self.adopted
                || (self.cli_token_only() && self.cli_session_identity.is_some()))
    }

    /// Auto always requests a sandboxed kernel. Only a sandbox backend can confine it.
    pub fn configure_auto_classifier(&mut self, flags: &Flags, confinement: Option<Confinement>) {
        self.auto_may_skip_classifier =
            !flags.on(Flag::ClaudeAutoClassifier) && confinement == Some(Confinement::Sandbox);
    }

    /// Program with the isolated config dir and a cleaned environment. Claude
    /// Code reads and renews its own login there: orcharness never hands it a token.
    /// The CLI's login runs without `CLAUDE_CONFIG_DIR`, in a folder orcharness leaves as
    /// it is, except under the engine sandbox on Linux and Windows
    /// ([`accounts::CLI_TOKEN_ONLY`]): there it runs in `claude-cli` with the CLI's current
    /// access token, renewed first by the CLI on the host when it is about to expire.
    pub fn base_command(&self) -> std::io::Result<Command> {
        self.base_command_excluding(None)
    }

    fn base_command_excluding(&self, excluded: Option<&Path>) -> std::io::Result<Command> {
        self.base_command_for(excluded, false)
    }

    fn base_command_for(
        &self,
        excluded: Option<&Path>,
        background_title: bool,
    ) -> std::io::Result<Command> {
        let cli = self.account.is_cli();
        // Claude Code keeps its own files in a folder of orcharness's: every account's,
        // and the CLI's login when only its token reaches the sandbox.
        let token_only = self.cli_token_only();
        let own_dir = !cli || token_only;
        let claude_dir = self.claude_dir();
        if own_dir {
            std::fs::create_dir_all(claude_dir)?;
            orcharness_kernel_platform::restrict_dir(claude_dir)?;
        }
        let (program, leading) = self
            .program
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty claude program"))?;
        let mut sandbox_tmp = None;
        let mut command = match (&self.sandbox, self.mode) {
            (Some(sandbox), Mode::Orcharness) => {
                let binary =
                    orcharness_kernel_sandbox::resolve_program(program).ok_or_else(|| {
                        std::io::Error::other(format!("claude not found: {program:?}"))
                    })?;
                let tmp = self.work_dir.join("tmp");
                std::fs::create_dir_all(&tmp)?;
                orcharness_kernel_platform::restrict_dir(&self.work_dir)?;
                let mut writable = vec![claude_dir.to_path_buf()];
                if !own_dir {
                    writable.push(self.work_dir.clone());
                }
                let mut profile = sandbox.profile(&binary, &writable);
                profile.denied.extend(excluded.map(Path::to_path_buf));
                if !own_dir {
                    profile.writable_siblings = vec![accounts::cli_config_file()];
                }
                let mut command = orcharness_kernel_sandbox::command(&binary, leading, &profile)
                    .map_err(std::io::Error::other)?;
                // The inherited directory is not readable here; agent sessions
                // then move to the task worktree.
                command.env("TMPDIR", &tmp).current_dir(&self.work_dir);
                // The CLI's login on macOS is found from the real home.
                if own_dir {
                    orcharness_kernel_sandbox::set_home(&mut command, claude_dir, &tmp);
                }
                sandbox_tmp = Some(tmp);
                command
            }
            #[cfg(windows)]
            _ if background_title => {
                let binary = orcharness_kernel_sandbox::resolve_program(program)
                    .ok_or_else(|| std::io::Error::other("Claude Code not found"))?;
                // The Windows launcher keeps its entire job tied to the daemon.
                orcharness_kernel_sandbox::unconfined_command(&binary, leading)
                    .map_err(std::io::Error::other)?
            }
            _ => {
                let mut command = Command::new(program);
                command.args(leading);
                command
            }
        };
        // Without regard to case: Windows reads `anthropic_api_key` as `ANTHROPIC_API_KEY`,
        // and a second identity must never sit beside the one orcharness sets.
        for (key, _) in std::env::vars_os() {
            if inherited_identity(&key.to_string_lossy()) {
                command.env_remove(&key);
            }
        }
        // npm's and pnpm's `claude` may start through `node`.
        orcharness_kernel_core::engine_env::withhold(&mut command);
        if own_dir {
            command.env("CLAUDE_CONFIG_DIR", claude_dir);
        }
        // npm's `claude` needs `node` from the login shell's PATH.
        command.env("PATH", orcharness_kernel_platform::shell_path::login_path());
        if let Some(tmp) = sandbox_tmp {
            // Otherwise Claude Code uses /tmp/claude-<uid>, shared with every other
            // Claude Code session of the machine and denied by the profile.
            command.env("CLAUDE_CODE_TMPDIR", tmp);
            // In an AppContainer Claude Code waits out both budgets of its published model
            // catalog at every start (1.5 s then 2 s, measured with 2.1.332) and goes on
            // without it. A value that is not an address turns that one path off; the
            // catalog its API serves to a signed-in account is another path, left as it is.
            if cfg!(windows) && std::env::var_os(PUBLISHED_CATALOG_KEPT_ENV).is_none() {
                command.env(PUBLISHED_CATALOG_ENV, "off");
            }
        }
        // The binary must not replace itself from under a running session.
        command.env("DISABLE_AUTOUPDATER", "1");
        // Last: nothing above removes or replaces it.
        if let Some(gateway) = self.gateway {
            // Its key, and only its key: no other identity beside it.
            if cli || self.secret_env.names() != [AUTH_TOKEN_ENV] {
                return Err(std::io::Error::other(
                    "a Claude Code gateway takes its key, and nothing else",
                ));
            }
            for (name, value) in gateway.env() {
                command.env(name, value);
            }
            self.secret_env
                .apply(&mut command, &[AUTH_TOKEN_ENV])
                .map_err(std::io::Error::other)?;
        } else if !self.secret_env.is_empty() {
            if cli {
                return Err(std::io::Error::other(
                    "an API key does not go with the Claude Code CLI login",
                ));
            }
            // One identity: Claude Code would prefer the key over the token.
            #[cfg(feature = "tbench")]
            if self.secret_env.names().len() != 1 {
                return Err(std::io::Error::other(
                    "Claude Code gets one identity only: the API key or the OAuth token",
                ));
            }
            self.secret_env
                .apply(&mut command, CREDENTIAL_ENV)
                .map_err(std::io::Error::other)?;
        } else if token_only {
            // The CLI's access token alone, read now: renewed by the CLI itself, on the
            // host, when it is about to expire. Never its refresh token, never logged.
            let file = accounts::cli_credentials_file();
            let login = if !background_title {
                accounts::cli_access_token(&file, || {
                    auth::renew_cli_login(self).map_err(|e| e.to_string())
                })
            } else {
                // A background request must not race the main launch to renew a single-use token.
                accounts::cli_current_token(&file).and_then(|(login, fresh)| {
                    fresh
                        .then_some(login)
                        .ok_or_else(|| "Claude Code login needs renewal".into())
                })
            }
            .map_err(std::io::Error::other)?;
            if let Some(expected) = &self.cli_session_identity {
                // A sign-in while the host is preparing this command must not launch an
                // old transcript with the new account's token.
                let current = auth::cli_status(self)
                    .ok()
                    .and_then(|status| status.session_identity());
                let login_matches = accounts::cli_current_token(&accounts::cli_credentials_file())
                    .is_ok_and(|(current, usable)| {
                        usable && current.token.expose() == login.token.expose()
                    });
                if current.as_ref() != Some(expected) || !login_matches {
                    return Err(std::io::Error::other(CLI_ACCOUNT_CHANGED));
                }
            }
            command.env(CLI_TOKEN_ENV, login.token.expose());
            // A token alone makes Claude Code assume the scope `user:inference` only, and
            // then it arms `claude-opus-4-8` rather than `claude-opus-5` as the refusal
            // fallback of a first-party login (2.1.336: `Ul()` walks the Opus line-up down
            // one model when the login lacks `user:profile`), while the CLI on its own login
            // arms `claude-opus-5`. Its login's real scopes keep the two alike. Tied to the
            // fallback on purpose: Claude Code gates other behaviours on `user:profile`,
            // not inventoried yet.
            if let Some(scopes) = login.scopes.filter(|_| self.refusal_fallback) {
                command.env(CLI_SCOPES_ENV, scopes.join(" "));
            }
            // Without its plan, Claude Code 2.1.340 on a token alone runs Sonnet 5.5 as its
            // default while the CLI on its own Max login, and the catalog this process
            // lists, say Opus 5.5 (09/12/2026, orcharness#204).
            if let Some(plan) = login.subscription_type {
                command.env(CLI_SUBSCRIPTION_ENV, plan);
            }
            if let Some(tier) = login.rate_limit_tier {
                command.env(CLI_RATE_LIMIT_TIER_ENV, tier);
            }
        }
        Ok(command)
    }

    fn one_shot_command(
        &self,
        cwd: &Path,
        scope: &orcharness_kernel_core::engine::WebSearchSandbox,
    ) -> std::io::Result<Command> {
        let search = scope.allow_web_search;
        let tools = if search { "WebSearch" } else { "" };
        let instructions = if search {
            "You perform a single public web search and return structured results."
        } else {
            orcharness_kernel_core::engine::SIDE_QUESTION_INSTRUCTIONS
        };
        let mut command = self.base_command_excluding(Some(&scope.worktree))?;
        command.current_dir(cwd).args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--input-format",
            "stream-json",
            "--no-session-persistence",
            "--safe-mode",
            "--restricted",
            "--setting-sources=",
            "--disable-slash-commands",
            "--strict-mcp-config",
            "--mcp-config",
            r#"{"mcpServers":{}}"#,
            "--settings",
            r#"{"disableAllHooks":true}"#,
            "--no-chrome",
            "--tools",
            tools,
            "--allowedTools",
            tools,
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
            "--system-prompt",
            instructions,
        ]);
        if let Some(model) = &self.model {
            command.arg("--model").arg(model);
        }
        if !search {
            if let Some(effort) = &self.effort {
                command.arg("--effort").arg(effort);
            }
        }
        command.env("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1");
        Ok(command)
    }

    /// `claude -p` in stream-json, both ways, with the control protocol on stdio.
    pub fn agent_command(&self, cwd: &Path, tool_timeout: Duration) -> std::io::Result<Command> {
        let mut command = match &self.sdk_bridge {
            Some(bridge) => sdk::command(self, bridge)?,
            None => self.base_command()?,
        };
        if self.refusal_fallback {
            command.env(REFUSAL_CATCH_ALL_ENV, "1");
        } else {
            command.env("CLAUDE_CODE_DISABLE_REFUSAL_FALLBACK", "1");
        }
        command.current_dir(cwd).args([
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--input-format",
            "stream-json",
            "--disable-slash-commands",
        ]);
        if !self.keeps_sessions() {
            command.arg("--no-session-persistence");
        }
        let (session, resume) = match self.sdk_bridge {
            Some(_) => ("--orcharness-sdk-session", "--orcharness-sdk-resume"),
            None => ("--session-id", "--resume"),
        };
        let requested = self
            .requested_session
            .as_ref()
            .filter(|_| self.keeps_sessions());
        if let (Some(source), Some(id)) = (&self.fork_from, requested) {
            // Both to the bridge: it forks.
            command.arg(resume).arg(source).arg(session).arg(id);
            if self.sdk_bridge.is_none() {
                command.arg("--fork-session");
            }
        } else if let Some(id) = self
            .resume_session
            .as_ref()
            .filter(|_| self.keeps_sessions())
        {
            command.arg(resume).arg(id);
        } else if let Some(id) = requested {
            command.arg(session).arg(id);
        }
        if self.sdk_bridge.is_none() {
            command.args(["--thinking-display", "summarized"]);
        }
        if self.sdk_bridge.is_some() && self.harness_compaction {
            command.arg("--orcharness-sdk-harness-compaction");
        }
        if self.mode == Mode::Orcharness {
            // Text as it is written, for the window: `stream_event`.
            command.arg("--include-partial-messages");
        }
        if let Some(model) = &self.model {
            command.arg("--model").arg(model);
        }
        if self.fast {
            command.args(["--fast-mode", "on"]);
        }
        if let Some(effort) = &self.effort {
            command.arg("--effort").arg(effort);
        }
        if let (Some(ttl), Mode::Orcharness) = (self.prompt_cache_ttl, self.mode) {
            command.env("CLAUDE_CODE_PROMPT_CACHE_TTL", ttl.as_str());
        }
        // The same rules block as every engine gets; native Claude Code reads the
        // project's CLAUDE.md itself, as shipped.
        let (base, rules) = match self.mode {
            Mode::Orcharness => (self.capabilities.instructions(), self.rules.as_deref()),
            Mode::Native | Mode::Bypass => (
                orcharness_kernel_core::engine::NATIVE_INSTRUCTIONS.to_owned(),
                None,
            ),
        };
        let note = self.extra_instructions.as_deref();
        let instructions = orcharness_kernel_core::engine::compose_instructions(&base, rules, note);
        // The short instructions stand alone; the others follow Claude Code's own prompt.
        let prompt = match self.mode == Mode::Orcharness && self.capabilities.is_short() {
            true => "--system-prompt",
            false => "--append-system-prompt",
        };
        command.arg(prompt).arg(instructions);
        match self.mode {
            Mode::Orcharness => {
                let server = json!({ "mcpServers": { MCP_SERVER: {
                    "type": "sdk", "name": MCP_SERVER, "timeout": tool_timeout.as_millis() as u64,
                } } });
                command
                    .args([
                        "--tools",
                        if self.native_search() { WEB_SEARCH } else { "" },
                    ])
                    .arg("--mcp-config")
                    .arg(server.to_string())
                    .arg("--strict-mcp-config")
                    // The worktree path and git status leave the system prompt
                    // for the first message: the prompt, tool and instructions
                    // included, is then the same for every task and stays cached.
                    .arg("--exclude-dynamic-system-prompt-sections")
                    // Settings, plugins and CLAUDE.md could carry hooks: commands
                    // run outside the kernel. Safe mode also turns hooks off.
                    .arg("--setting-sources=")
                    .arg("--safe-mode")
                    .args(["--permission-mode", "default"])
                    .args(["--permission-prompt-tool", "stdio"]);
                let mut allowed = engine::allowed_tools(&self.capabilities);
                if self.native_search() {
                    allowed = [allowed.as_str(), WEB_SEARCH]
                        .into_iter()
                        .filter(|name| !name.is_empty())
                        .collect::<Vec<_>>()
                        .join(",");
                }
                if !allowed.is_empty() {
                    command.args(["--allowedTools", &allowed]);
                }
            }
            Mode::Native | Mode::Bypass => {
                if self.mode == Mode::Bypass {
                    command
                        .args(["--permission-mode", "bypassPermissions"])
                        .arg("--allow-dangerously-skip-permissions");
                } else {
                    command.args(["--permission-mode", "acceptEdits"]);
                }
                let mut settings = native_settings();
                if self.account.is_cli() {
                    // The CLI's login reads ~/.claude: without these, native Claude Code
                    // brings the user's CLAUDE.md, plugins, hooks and MCP servers (measured
                    // with 2.1.319: 172 MCP tools, +10 k tokens of context), and stops being
                    // the Claude Code of an empty config dir that the `default` account runs.
                    // The task's own settings and CLAUDE.md stay, as for that account.
                    command
                        .arg("--setting-sources=project,local")
                        .arg("--strict-mcp-config");
                    // `project` also reads the CLAUDE.md of every folder above the task: for
                    // a task under the home folder, `~/.claude/CLAUDE.md` and its rules came
                    // in as project memory (measured with 2.1.336). An absolute pattern; `~`
                    // is not expanded there.
                    let user = self.config_dir.join("**");
                    settings["claudeMdExcludes"] =
                        json!([user.to_string_lossy().replace('\\', "/")]);
                }
                command
                    .args(["--permission-prompts", "none"])
                    .args(["--disallowedTools", "WebSearch,WebFetch"])
                    .arg("--settings")
                    .arg(settings.to_string());
            }
        }
        Ok(command)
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
    fn an_instance_api_key_is_set_after_the_inherited_ones_are_removed() {
        use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
        std::env::set_var("ANTHROPIC_BASE_URL", "https://outside.invalid");
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        let key = |name: &str| {
            SecretEnv::new(vec![(
                name.into(),
                SecretValue::new("fake-key-0123456789".into()),
            )])
        };
        config.secret_env = key(API_KEY_ENV);
        assert!(!format!("{config:?}").contains("fake-key"));
        let command = config.base_command().unwrap();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env(API_KEY_ENV), Some(Some("fake-key-0123456789".into())));
        assert_eq!(env("ANTHROPIC_BASE_URL"), Some(None), "inherited, removed");
        // Never an OAuth token (outside the bench binary), nor a key with the CLI's login.
        config.secret_env = key("CLAUDE_CODE_OAUTH_TOKEN");
        assert_eq!(config.base_command().is_ok(), cfg!(feature = "tbench"));
        config.secret_env = key(API_KEY_ENV);
        config.account = accounts::AccountId::cli();
        assert!(config.base_command().is_err());
    }

    /// Under an AppContainer Claude Code is given no address for its published model
    /// catalog, whose two waits it would otherwise sit through at every start; anywhere
    /// else, and outside the sandbox, its environment says nothing of it.
    #[test]
    fn the_published_catalog_gets_no_address_under_an_appcontainer_only() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec![std::env::current_exe().unwrap().into()];
        let named = |command: &std::process::Command| {
            command
                .get_envs()
                .find(|(key, _)| *key == PUBLISHED_CATALOG_ENV)
                .map(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(named(&config.base_command().unwrap()), None, "unsandboxed");
        config.sandbox = Some(EngineSandbox::default());
        let expected = cfg!(windows).then(|| Some("off".to_owned()));
        assert_eq!(named(&config.base_command().unwrap()), expected);
    }

    /// OpenRouter as its documentation sets Claude Code up: its address, the key as a
    /// bearer token, `ANTHROPIC_API_KEY` explicitly empty, the model aliases.
    #[test]
    fn a_gateway_gets_its_address_its_token_and_an_empty_api_key() {
        use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
        std::env::set_var("ANTHROPIC_AUTH_TOKEN", "inherited-token");
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.gateway = Some(Gateway::OpenRouter);
        let key = |name: &str| {
            SecretEnv::new(vec![(
                name.into(),
                SecretValue::new("sk-or-v1-fake0123".into()),
            )])
        };
        config.secret_env = key(AUTH_TOKEN_ENV);
        assert!(!format!("{config:?}").contains("sk-or"));
        let command = config.base_command().unwrap();
        let set: std::collections::BTreeMap<String, String> = command
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .filter(|(k, _)| k.starts_with("ANTHROPIC") || k.starts_with("CLAUDE_CODE_SUBAGENT"))
            .collect();
        let expected: std::collections::BTreeMap<String, String> = [
            ("ANTHROPIC_BASE_URL", "https://openrouter.ai/api"),
            ("ANTHROPIC_AUTH_TOKEN", "sk-or-v1-fake0123"),
            ("ANTHROPIC_API_KEY", ""),
            (
                "ANTHROPIC_DEFAULT_OPUS_MODEL",
                "~anthropic/claude-opus-latest[1m]",
            ),
            (
                "ANTHROPIC_DEFAULT_SONNET_MODEL",
                "~anthropic/claude-sonnet-latest[1m]",
            ),
            (
                "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                "~anthropic/claude-haiku-latest",
            ),
            (
                "ANTHROPIC_DEFAULT_FABLE_MODEL",
                "~anthropic/claude-fable-latest[1m]",
            ),
            (
                "CLAUDE_CODE_SUBAGENT_MODEL",
                "~anthropic/claude-sonnet-latest[1m]",
            ),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
        assert_eq!(set, expected);
        // The gateway takes its token only: no API key, nothing without a key.
        config.secret_env = key(API_KEY_ENV);
        assert!(config.base_command().is_err());
        config.secret_env = SecretEnv::default();
        assert!(config.base_command().is_err());
        // Without the gateway, its token is refused.
        config.gateway = None;
        config.secret_env = key(AUTH_TOKEN_ENV);
        assert!(config.base_command().is_err());
    }

    /// The product rule: a build for the user sets no OAuth token on Claude Code, whatever
    /// `secret_env` carries.
    #[cfg(not(feature = "tbench"))]
    #[test]
    fn the_default_build_never_hands_claude_code_an_oauth_token() {
        use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        let token = SecretValue::new("sk-ant-oat01-FAKE".into());
        config.secret_env = SecretEnv::new(vec![("CLAUDE_CODE_OAUTH_TOKEN".into(), token.clone())]);
        assert!(config.base_command().is_err());
        config.secret_env = SecretEnv::new(vec![
            (
                API_KEY_ENV.into(),
                SecretValue::new("fake-key-0123456789".into()),
            ),
            ("CLAUDE_CODE_OAUTH_TOKEN".into(), token),
        ]);
        assert!(config.base_command().is_err());
        config.secret_env = SecretEnv::default();
        let command = config.base_command().unwrap();
        let token_set = command
            .get_envs()
            .any(|(k, v)| k == "CLAUDE_CODE_OAUTH_TOKEN" && v.is_some());
        assert!(!token_set);
        assert_eq!(CREDENTIAL_ENV, [API_KEY_ENV]);
    }

    /// Bench binary: the operator's token reaches Claude Code under its own name, after the
    /// inherited variables are removed; alone, never with the CLI's login, a key or a gateway.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_binary_hands_claude_code_the_operators_oauth_token_alone() {
        use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        let secret = |name: &str, value: &str| (name.to_owned(), SecretValue::new(value.into()));
        config.secret_env = SecretEnv::new(vec![secret(OAUTH_TOKEN_ENV, "sk-ant-oat01-FAKE")]);
        assert!(!format!("{config:?}").contains("sk-ant-oat01"));
        let command = config.base_command().unwrap();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env(OAUTH_TOKEN_ENV), Some(Some("sk-ant-oat01-FAKE".into())));
        assert!(
            !matches!(env(API_KEY_ENV), Some(Some(_))),
            "no key beside it"
        );
        assert!(env("CLAUDE_CONFIG_DIR").is_some_and(|v| v.is_some()));
        config.secret_env = SecretEnv::new(vec![
            secret(API_KEY_ENV, "fake-key-0123456789"),
            secret(OAUTH_TOKEN_ENV, "sk-ant-oat01-FAKE"),
        ]);
        assert!(config.base_command().is_err());
        config.secret_env = SecretEnv::new(vec![secret(OAUTH_TOKEN_ENV, "sk-ant-oat01-FAKE")]);
        config.gateway = Some(Gateway::OpenRouter);
        assert!(config.base_command().is_err());
        config.gateway = None;
        config.account = accounts::AccountId::cli();
        assert!(config.base_command().is_err());
    }

    /// Windows reads environment names without regard to case: an inherited lowercase
    /// identity is removed as its uppercase form is, on every platform.
    #[test]
    fn an_inherited_identity_is_removed_whatever_its_case() {
        std::env::set_var("anthropic_api_key_orcharness_kernel_test", "x");
        std::env::set_var("Claude_Code_OAuth_Token_Orcharness_Test", "x");
        let dir = tempfile::tempdir().unwrap();
        let command = ClaudeConfig::isolated(dir.path()).base_command().unwrap();
        assert!(withheld(
            &command,
            "anthropic_api_key_orcharness_kernel_test"
        ));
        assert!(withheld(
            &command,
            "Claude_Code_OAuth_Token_Orcharness_Test"
        ));
        assert!(inherited_identity("cmux_hook") && !inherited_identity("PATH"));
    }

    /// A key set under another case of its name (what Windows keeps when it replaces an
    /// inherited `anthropic_api_key`) is still one of the values to mask.
    #[test]
    fn secret_values_are_found_whatever_the_case_of_their_name() {
        let mut command = std::process::Command::new("claude");
        command
            .env("anthropic_api_key", "fake-key-lowercase-0123")
            .env("Claude_Code_OAuth_Token", "fake-token-mixedcase-0123")
            .env("OTHER", "not-a-secret-0123");
        let found: Vec<String> = secret_values(&command)
            .iter()
            .map(|v| v.expose().to_owned())
            .collect();
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(!found.iter().any(|v| v.starts_with("not-a-secret")));
    }

    #[test]
    fn claude_code_never_gets_what_loads_code_into_node() {
        std::env::set_var("NODE_PATH", "/outside/node_modules");
        let dir = tempfile::tempdir().unwrap();
        let config = ClaudeConfig::isolated(dir.path());
        assert!(withheld(&config.base_command().unwrap(), "NODE_PATH"));
    }

    fn agent(mode: Mode, ttl: Option<CacheTtl>) -> (Vec<String>, Option<String>) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec!["claude".into()];
        config.mode = mode;
        config.prompt_cache_ttl = ttl;
        let command = config
            .agent_command(dir.path(), Duration::from_secs(1))
            .unwrap();
        let args = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let env = |name: &str| {
            command
                .get_envs()
                .find(|(key, _)| *key == name)
                .and_then(|(_, value)| value.map(|v| v.to_string_lossy().into_owned()))
        };
        assert_eq!(env("CLAUDE_STREAM_IDLE_TIMEOUT_MS"), None);
        assert_eq!(env("CLAUDE_BYTE_STREAM_IDLE_TIMEOUT_MS"), None);
        (args, env("CLAUDE_CODE_PROMPT_CACHE_TTL"))
    }

    /// The CLI's login runs on Claude Code's default configuration, with the same
    /// isolation as any orcharness session: no settings, hooks, MCP servers, slash
    /// commands nor saved transcript of the user's, and no stray key in the way.
    #[test]
    fn the_cli_account_keeps_the_default_config_and_orcharness_kernel_isolation() {
        std::env::set_var("ANTHROPIC_API_KEY_ORCHARNESS_KERNEL_TEST", "x");
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::for_account(dir.path(), &accounts::AccountId::cli());
        config.program = vec!["claude".into()];
        let command = config
            .agent_command(dir.path(), Duration::from_secs(1))
            .unwrap();
        let args: Vec<String> = command
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for flag in [
            "--setting-sources=",
            "--safe-mode",
            "--strict-mcp-config",
            "--no-session-persistence",
            "--disable-slash-commands",
        ] {
            assert!(args.iter().any(|a| a == flag), "{flag} missing: {args:?}");
        }
        let tools = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[tools + 1], "");
        let envs: Vec<(String, Option<String>)> = command
            .get_envs()
            .map(|(k, v)| {
                let v = v.map(|v| v.to_string_lossy().into_owned());
                (k.to_string_lossy().into_owned(), v)
            })
            .collect();
        let set = |key: &str| envs.iter().any(|(k, v)| k == key && v.is_some());
        assert!(!set("CLAUDE_CONFIG_DIR"), "Claude Code reads ~/.claude");
        assert!(
            !envs.iter().any(|(k, _)| k == "HOME"),
            "the real home stays"
        );
        assert!(envs.contains(&("ANTHROPIC_API_KEY_ORCHARNESS_KERNEL_TEST".into(), None)));
    }

    #[test]
    fn direct_claude_requests_thinking_summaries() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec!["claude".into()];
        let command = config
            .agent_command(dir.path(), Duration::from_secs(1))
            .unwrap();
        let args: Vec<_> = command.get_args().collect();
        assert!(args
            .windows(2)
            .any(|pair| pair == ["--thinking-display", "summarized"]));
    }

    /// The CLI account never keeps a session in the user's `~/.claude`, whatever asks for
    /// it: the host, or `runtime.context` through the SDK bridge (`enable_runtime`).
    #[test]
    fn the_cli_account_never_keeps_a_session_even_under_the_runtime_context() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::for_account(dir.path(), &accounts::AccountId::cli());
        config.program = vec!["/bin/sh".into()];
        config.sdk_bridge = Some(dir.path().join("orcharness-kernel-claude-sdk"));
        config.persist_session = true;
        config.harness_compaction = true;
        config.requested_session = Some("11111111-2222-4333-a444-555555555555".into());
        config.resume_session = Some("66666666-2222-4333-a444-555555555555".into());
        assert!(!config.keeps_sessions());
        let args: Vec<String> = config
            .agent_command(dir.path(), Duration::from_secs(1))
            .unwrap()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.iter().any(|a| a == "--no-session-persistence"),
            "{args:?}"
        );
        for flag in ["--orcharness-sdk-session", "--orcharness-sdk-resume"] {
            assert!(!args.iter().any(|a| a == flag), "{flag}: {args:?}");
        }
    }

    /// Native Claude Code on the CLI's login leaves the user's settings and MCP
    /// servers out, like the empty config dir of `default`, and keeps the task's.
    #[test]
    fn native_claude_on_the_cli_account_leaves_the_user_configuration_out() {
        let dir = tempfile::tempdir().unwrap();
        for (account, isolated) in [
            (accounts::AccountId::cli(), true),
            (accounts::AccountId::default(), false),
        ] {
            for mode in [Mode::Native, Mode::Bypass] {
                let mut config = ClaudeConfig::for_account(dir.path(), &account);
                config.program = vec!["claude".into()];
                config.mode = mode;
                let args: Vec<String> = config
                    .agent_command(dir.path(), Duration::from_secs(1))
                    .unwrap()
                    .get_args()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                for flag in ["--setting-sources=project,local", "--strict-mcp-config"] {
                    assert_eq!(args.iter().any(|a| a == flag), isolated, "{flag}: {args:?}");
                }
                assert!(
                    !args.iter().any(|a| a == "--safe-mode"),
                    "native Claude Code keeps the task's CLAUDE.md"
                );
                // The user's own CLAUDE.md is not read through a task under the home folder.
                let settings = args.iter().position(|a| a == "--settings").unwrap();
                let settings: serde_json::Value =
                    serde_json::from_str(&args[settings + 1]).unwrap();
                let excluded = config.config_dir.join("**");
                assert_eq!(
                    settings["claudeMdExcludes"] == json!([excluded.to_string_lossy()]),
                    isolated,
                    "{settings}"
                );
            }
        }
    }

    /// `claude.short_prompt`: orcharness's instructions stand in place of Claude Code's own
    /// prompt, the rules after them.
    #[test]
    fn the_short_instructions_replace_claude_codes_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec!["claude".into()];
        config.mode = Mode::Orcharness;
        config.capabilities.short = true;
        config.rules = Some("# Project rules\n\nUse tabs.".into());
        let command = config
            .agent_command(dir.path(), Duration::from_secs(1))
            .unwrap();
        let args: Vec<_> = command.get_args().map(|a| a.to_string_lossy()).collect();
        assert!(!args.iter().any(|a| a == "--append-system-prompt"));
        let at = args.iter().position(|a| a == "--system-prompt").unwrap();
        let expected = config.capabilities.instructions();
        assert_eq!(
            args[at + 1],
            format!("{expected}\n\n# Project rules\n\nUse tabs.")
        );
    }

    /// The rules block reaches `--append-system-prompt` as orcharness gave it, in orcharness
    /// mode only, where Claude Code reads no `CLAUDE.md` of its own.
    #[test]
    fn the_project_rules_go_as_is_into_the_appended_system_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let rules = "# Project rules\n\n<rules path=\"AGENTS.md\">\nUse tabs.\n</rules>";
        let appended = |mode: Mode| {
            let mut config = ClaudeConfig::isolated(dir.path());
            config.program = vec!["claude".into()];
            config.mode = mode;
            config.rules = Some(rules.into());
            config.extra_instructions = Some("recap".into());
            let args: Vec<String> = config
                .agent_command(dir.path(), Duration::from_secs(1))
                .unwrap()
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect();
            let at = args
                .iter()
                .position(|a| a == "--append-system-prompt")
                .unwrap();
            (args[at + 1].clone(), args)
        };
        let (orcharness, args) = appended(Mode::Orcharness);
        assert_eq!(
            orcharness,
            orcharness_kernel_core::engine::compose_instructions(
                &orcharness_kernel_core::engine::Capabilities::default().instructions(),
                Some(rules),
                Some("recap")
            )
        );
        assert!(orcharness.contains(rules));
        for flag in ["--setting-sources=", "--safe-mode"] {
            assert!(args.iter().any(|a| a == flag), "{flag}");
        }
        let (native, _) = appended(Mode::Native);
        assert!(!native.contains("Project rules"));
    }

    #[test]
    fn the_cache_ttl_is_passed_to_orcharness_kernel_only_and_orcharness_kernel_keeps_its_prompt_static(
    ) {
        let dynamic = "--exclude-dynamic-system-prompt-sections".to_owned();
        let (args, ttl) = agent(Mode::Orcharness, Some(CacheTtl::FiveMinutes));
        assert_eq!(ttl.as_deref(), Some("5m"));
        assert!(args.contains(&dynamic));
        let (args, ttl) = agent(Mode::Native, Some(CacheTtl::FiveMinutes));
        assert_eq!(ttl, None, "native Claude Code keeps its own cache lifetime");
        assert!(
            !args.contains(&dynamic),
            "native Claude Code stays as shipped"
        );
        assert_eq!(CacheTtl::parse("1h"), Ok(CacheTtl::OneHour));
        assert!(CacheTtl::parse("10m").is_err());
    }

    #[cfg(unix)]
    fn executable(path: &Path, text: &str) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::executable_fixture::write(path, text, 0o755);
        path.to_path_buf()
    }

    /// The native installer's layout: its current version linked from `~/.local/bin`,
    /// the validated one still kept beside it.
    #[cfg(unix)]
    #[test]
    fn the_current_claude_is_preferred_to_the_validated_version_kept_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let versions = home.join(".local/share/claude/versions");
        executable(&versions.join(CLAUDE_VERSION), "#!/usr/bin/env node\n");
        let latest = executable(&versions.join("9.9.9"), "#!/usr/bin/env node\n");
        let native = home.join(".local/bin/claude");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&latest, &native).unwrap();
        let path_dir = dir.path().join("path");
        executable(&path_dir.join("claude"), "#!/usr/bin/env node\n");
        let unread = || panic!("the login PATH is read only without a native claude");
        // The link itself: the maintenance owner `~/.local/bin/claude` is detected by it.
        assert_eq!(machine_program(None, Some(&home), unread), Some(native));
        // `ORCHARNESS_KERNEL_CLAUDE` still comes first.
        assert_eq!(
            machine_program(Some("/named/claude".into()), Some(&home), unread),
            Some(PathBuf::from("/named/claude"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn without_a_native_claude_the_path_s_first_real_one_runs_never_a_kept_version() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        // A version left by the installer without its `~/.local/bin` link: not run.
        executable(
            &home
                .join(".local/share/claude/versions")
                .join(CLAUDE_VERSION),
            "#!/usr/bin/env node\n",
        );
        let none = || OsString::new();
        assert_eq!(machine_program(None, Some(&home), none), None);
        // A dangling link is no program either.
        let native = home.join(".local/bin/claude");
        std::fs::create_dir_all(native.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(home.join("gone"), &native).unwrap();
        assert_eq!(machine_program(None, Some(&home), none), None);
        // Along the PATH, a shell wrapper (cmux's) is skipped for the real one.
        executable(
            &dir.path().join("wrapper/claude"),
            "#!/bin/zsh\nexec claude --settings x \"$@\"\n",
        );
        let real = executable(&dir.path().join("real/claude"), "#!/usr/bin/env node\n");
        let path =
            || std::env::join_paths([dir.path().join("wrapper"), dir.path().join("real")]).unwrap();
        assert_eq!(machine_program(None, Some(&home), path), Some(real.clone()));
        assert_eq!(machine_program(None, None, path), Some(real));
        assert_eq!(native_installer_version("0.0.0-absent"), None);
    }
}
