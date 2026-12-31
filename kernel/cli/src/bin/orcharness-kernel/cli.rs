//! Command-line options and what they resolve to (data directory, engine
//! configurations, windows, sockets).
use crate::engines::{EngineKind, ALL_ENGINES};
use orcharness_kernel::acp::AcpConfig;
use orcharness_kernel::analysis;
use orcharness_kernel::claude::accounts::AccountId;
use orcharness_kernel::claude::{CacheTtl, ClaudeConfig};
use orcharness_kernel::codex::{CodexConfig, EngineSandbox, ProgramChoice};
use orcharness_kernel::flags::{self, Flags};
use orcharness_kernel::harness::Budget;
use orcharness_kernel::kernel::Cap;
use orcharness_kernel::mcp::ServerSpec;
use orcharness_kernel::permissions::Scope;
use orcharness_kernel::usecase::bundled_cases_dir;
use orcharness_kernel_core::compat::Offline;
use orcharness_kernel_core::engine_env::{SecretEnv, SecretValue};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Clone, Default)]
pub struct Options {
    /// Per-run command diagnostics in the existing Python kernel.
    pub code_mode: bool,
    pub yes: bool,
    /// Reads the user's rule files, orcharness's and each agent's own, as Codescape does.
    pub user_rules: bool,
    pub grant: Option<Scope>,
    pub device: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub data: Option<PathBuf>,
    pub codex_home: Option<PathBuf>,
    pub credentials: Option<String>,
    pub turn_timeout: Option<u64>,
    pub cell_timeout: Option<u64>,
    /// Memory of each kernel and its processes (DEV-ESC-87).
    pub kernel_memory: Cap<u64>,
    /// CPU time of each cell, every process and core of its kernel.
    pub cell_cpu: Cap<Duration>,
    pub max_tool_calls: Option<usize>,
    /// Budget of each task this command starts (DEV-ESC-32).
    pub budget: Budget,
    /// Turns that run at once per engine (registry id), the others in line.
    pub max_agents: BTreeMap<String, usize>,
    pub in_place: bool,
    /// `task rebase --with-conflicts`: conflicts are laid out in the task's folder.
    pub with_conflicts: bool,
    /// `task publish --allow-tainted`: the human read the diff of a tainted task.
    pub allow_tainted: bool,
    /// `--workers`: the coordinating task of `run`, `usecase` and `bench` gets
    /// `spawn_task`, `plan_tasks`, `wait` and `result` (benchmark enablement, off by default).
    pub workers: bool,
    /// `--claude-api-key-file`: a file holding the API key claude@orcharness runs on,
    /// deleted as soon as it is read. Bench binary only (`tbench`): the default CLI refuses it.
    pub claude_api_key_file: Option<PathBuf>,
    /// Its value, taken once at start ([`Options::take_bench_secrets`]).
    pub claude_api_key: Option<SecretValue>,
    /// `--claude-oauth-token-file`: a file holding the Claude Code OAuth token (the
    /// operator's `claude setup-token`) claude@orcharness runs on instead of an API key,
    /// deleted as soon as it is read. Bench binary only (`tbench`): the default CLI refuses
    /// the option and has no code that reads such a token.
    pub claude_oauth_token_file: Option<PathBuf>,
    /// Its value, taken once at start ([`Options::take_bench_secrets`]).
    #[cfg(feature = "tbench")]
    pub claude_oauth_token: Option<SecretValue>,
    /// `--codex-login-file`: a JSON file `{"access_token", "account_id"}`, a ChatGPT login
    /// without its refresh token for codex@orcharness (the bench's trial container never
    /// gets `auth.json`), deleted as soon as it is read. Bench binary only (`tbench`).
    pub codex_login_file: Option<PathBuf>,
    /// Its values, taken once at start ([`Options::take_bench_secrets`]).
    #[cfg(feature = "tbench")]
    pub codex_login: Option<orcharness_kernel::codex::auth::GivenLogin>,
    pub cases: Option<PathBuf>,
    pub engine: Option<String>,
    pub engines: Option<String>,
    pub claude_model: Option<String>,
    pub claude_effort: Option<String>,
    /// OpenCode model, `provider/model` as `opencode models` lists them.
    pub opencode_model: Option<String>,
    pub claude_home: Option<PathBuf>,
    /// Claude account of `login`, `logout`, `status` and runs; `default` without it.
    pub account: Option<String>,
    pub console: bool,
    pub claude_refusal_fallback: bool,
    pub claude_cache_ttl: Option<CacheTtl>,
    pub bench_dir: Option<PathBuf>,
    pub repeat: Option<usize>,
    pub flags: Vec<String>,
    pub toolchains: Vec<PathBuf>,
    pub review_config: Option<PathBuf>,
    /// `run`: consignes read from files, after those of the command line.
    pub consigne_files: Vec<PathBuf>,
    /// `run --background-wait <minutes>`: how long the command waits, after its last
    /// consigne, for the background commands the model left running (30 by default, 0: none).
    pub background_wait: Option<u64>,
    /// `run --goal`: the consignes are one goal's objective (`runtime.goal`, turned on by it).
    pub goal: bool,
    /// `--goal-check <command>`: run when the model claims the goal done.
    pub goal_checks: Vec<String>,
    pub goal_max_continuations: Option<u32>,
    pub goal_max_minutes: Option<u64>,
    pub goal_max_tokens: Option<u64>,
    pub request_review: bool,
    pub mcp: Vec<ServerSpec>,
    pub since: Option<String>,
    pub task: Option<String>,
    /// `task publish`: the branch is `orcharness/<branch>`, and the commit message.
    pub branch: Option<String>,
    pub message: Option<String>,
    pub json: bool,
    pub socket: Option<PathBuf>,
    pub after: Option<i64>,
    pub positional: Vec<String>,
}

pub fn parse() -> Result<Options, String> {
    parse_from(std::env::args().skip(1))
}

/// [`parse`] of these arguments (the program's name left out).
fn parse_from(mut args: impl Iterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or_else(|| format!("{name} expects a value"));
        match arg.as_str() {
            "--code-mode" => options.code_mode = true,
            "--yes" => options.yes = true,
            "--user-rules" => options.user_rules = true,
            "--with-conflicts" => options.with_conflicts = true,
            "--allow-tainted" => options.allow_tainted = true,
            "--grant" => {
                let text = value("--grant")?;
                options.grant =
                    Some(Scope::parse(&text).ok_or_else(|| {
                        format!("--grant expects once, turn or task, not {text}")
                    })?);
            }
            "--flag" => options.flags.push(value("--flag")?),
            "--toolchain" => options.toolchains.push(value("--toolchain")?.into()),
            "--review-config" => options.review_config = Some(value("--review-config")?.into()),
            "--consigne-file" => options
                .consigne_files
                .push(value("--consigne-file")?.into()),
            "--request-review" => options.request_review = true,
            "--goal" => {
                options.goal = true;
                // Recorded with the task like any flag given on the command line.
                options.flags.push("runtime.goal".into());
            }
            "--goal-check" => options.goal_checks.push(value("--goal-check")?),
            "--goal-max-continuations" => {
                options.goal_max_continuations = Some(
                    value("--goal-max-continuations")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--goal-max-continuations expects a positive integer")?,
                )
            }
            "--goal-max-minutes" => {
                options.goal_max_minutes = Some(
                    value("--goal-max-minutes")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--goal-max-minutes expects a positive integer")?,
                )
            }
            "--goal-max-tokens" => {
                options.goal_max_tokens = Some(
                    value("--goal-max-tokens")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--goal-max-tokens expects a positive integer")?,
                )
            }
            "--background-wait" => {
                options.background_wait = Some(
                    value("--background-wait")?
                        .parse()
                        .ok()
                        .filter(|minutes| *minutes <= 24 * 60)
                        .ok_or("--background-wait expects a number of minutes, from 0 to 1440")?,
                )
            }
            "--mcp" => {
                let spec = ServerSpec::parse(&value("--mcp")?)?;
                if options.mcp.iter().any(|s| s.name == spec.name) {
                    return Err(format!("--mcp: server {} given twice", spec.name));
                }
                options.mcp.push(spec);
            }
            "--since" => options.since = Some(value("--since")?),
            "--task" => options.task = Some(value("--task")?),
            "--branch" => options.branch = Some(value("--branch")?),
            "--message" => options.message = Some(value("--message")?),
            "--json" => options.json = true,
            "--socket" => options.socket = Some(value("--socket")?.into()),
            "--after" => {
                let text = value("--after")?;
                options.after = Some(
                    text.parse()
                        .map_err(|_| format!("--after expects an event number, not {text}"))?,
                );
            }
            "--device" => options.device = true,
            "--model" => options.model = Some(value("--model")?),
            "--claude-effort" => {
                let effort = value("--claude-effort")?;
                if !EFFORTS.contains(&effort.as_str()) {
                    return Err(format!("unknown Claude effort: {effort}"));
                }
                options.claude_effort = Some(effort);
            }
            "--effort" => {
                let effort = value("--effort")?;
                if !EFFORTS.contains(&effort.as_str()) {
                    return Err(format!(
                        "--effort expects {}, not {effort}",
                        EFFORTS.join(", ")
                    ));
                }
                options.effort = Some(effort);
            }
            "--data" => {
                let data = value("--data")?;
                // An empty value (an unset variable) would put the data in the current folder.
                if data.trim().is_empty() {
                    return Err("--data empty: give the data folder (harness_status.dataDir for the daemon's)".into());
                }
                options.data = Some(data.into());
            }
            "--codex-home" => options.codex_home = Some(value("--codex-home")?.into()),
            "--credentials" => options.credentials = Some(value("--credentials")?),
            "--turn-timeout" => {
                options.turn_timeout = Some(
                    value("--turn-timeout")?
                        .parse()
                        .map_err(|_| "--turn-timeout expects seconds")?,
                )
            }
            "--cell-timeout" => {
                options.cell_timeout = Some(positive(&value("--cell-timeout")?, "--cell-timeout")?)
            }
            "--kernel-memory" => {
                options.kernel_memory =
                    cap(&value("--kernel-memory")?, "--kernel-memory")?.map(|mib| mib * 1024 * 1024)
            }
            "--cell-cpu" => {
                options.cell_cpu =
                    cap(&value("--cell-cpu")?, "--cell-cpu")?.map(Duration::from_secs)
            }
            "--max-tool-calls" => {
                options.max_tool_calls =
                    Some(positive(&value("--max-tool-calls")?, "--max-tool-calls")? as usize)
            }
            "--budget-tokens" => {
                options.budget.tokens =
                    Some(positive(&value("--budget-tokens")?, "--budget-tokens")?)
            }
            "--budget-usd" => {
                let text = value("--budget-usd")?;
                let usd = text
                    .replace(',', ".")
                    .parse::<f64>()
                    .ok()
                    .filter(|usd| usd.is_finite() && *usd > 0.0)
                    .ok_or_else(|| {
                        format!("--budget-usd expects a positive amount in dollars, not {text}")
                    })?;
                options.budget.usd = Some(usd);
            }
            "--max-agents" => options.max_agents = max_agents(&value("--max-agents")?)?,
            "--in-place" => options.in_place = true,
            "--workers" => options.workers = true,
            "--claude-api-key-file" => {
                options.claude_api_key_file = Some(value("--claude-api-key-file")?.into())
            }
            "--claude-oauth-token-file" => {
                options.claude_oauth_token_file = Some(value("--claude-oauth-token-file")?.into())
            }
            "--codex-login-file" => {
                options.codex_login_file = Some(value("--codex-login-file")?.into())
            }
            "--cases" => options.cases = Some(value("--cases")?.into()),
            "--engine" => options.engine = Some(value("--engine")?),
            "--engines" => options.engines = Some(value("--engines")?),
            "--claude-model" => options.claude_model = Some(value("--claude-model")?),
            "--opencode-model" => options.opencode_model = Some(value("--opencode-model")?),
            "--claude-home" => options.claude_home = Some(value("--claude-home")?.into()),
            "--account" => options.account = Some(value("--account")?),
            "--console" => options.console = true,
            "--claude-refusal-fallback" => options.claude_refusal_fallback = true,
            "--claude-cache-ttl" => {
                options.claude_cache_ttl = Some(CacheTtl::parse(&value("--claude-cache-ttl")?)?)
            }
            "--bench-dir" => options.bench_dir = Some(value("--bench-dir")?.into()),
            "--repeat" => {
                options.repeat = Some(
                    value("--repeat")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--repeat expects a positive integer")?,
                )
            }
            "-h" | "--help" => options.positional = vec!["help".into()],
            flag if flag.starts_with("--") => return Err(format!("unknown option: {flag}")),
            _ => options.positional.push(arg),
        }
    }
    if !options.consigne_files.is_empty()
        && options.positional.first().map(String::as_str) != Some("run")
    {
        return Err("--consigne-file only works with run".into());
    }
    if options.background_wait.is_some()
        && options.positional.first().map(String::as_str) != Some("run")
    {
        return Err("--background-wait only works with run".into());
    }
    if options.code_mode
        && (options.positional.first().map(String::as_str) != Some("run")
            || !matches!(
                options.kind()?,
                EngineKind::Orcharness | EngineKind::OrcharnessClaude | EngineKind::OpenCode
            ))
    {
        return Err("--code-mode requires run with a Kernel engine".into());
    }
    if options.goal && options.positional.first().map(String::as_str) != Some("run") {
        return Err("--goal only works with run".into());
    }
    if !options.goal
        && (!options.goal_checks.is_empty()
            || options.goal_max_continuations.is_some()
            || options.goal_max_minutes.is_some()
            || options.goal_max_tokens.is_some())
    {
        return Err("--goal-check and --goal-max-* only work with --goal".into());
    }
    if options.grant.is_some() && !options.yes {
        return Err("--grant only works with --yes (otherwise, answer t or T to the card)".into());
    }
    options.check_bench_options()?;
    #[cfg(feature = "tbench")]
    options.take_bench_secrets()?;
    Ok(options)
}

/// What `claude setup-token` prints: a Claude Code OAuth token, never an API key.
#[cfg(feature = "tbench")]
const OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat";

/// The trimmed content of a bench secret file, which is deleted whatever it holds: the
/// command stops when it cannot be, the secret would stay readable in the trial.
#[cfg(feature = "tbench")]
fn take_secret_file(option: &str, path: &Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path);
    let removed = std::fs::remove_file(path);
    let text = text.map_err(|e| format!("{option}: {} unreadable ({e})", path.display()))?;
    removed.map_err(|e| {
        format!(
            "{option}: {} not deleted ({e}): the secret would stay readable, stopping",
            path.display()
        )
    })?;
    Some(text.trim().to_owned())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("{option}: {} empty", path.display()))
}

/// Reasoning efforts Codex accepts for `model_reasoning_effort`.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `codex=2,claude=3`: turns of each engine (registry id) that may run at once.
fn max_agents(text: &str) -> Result<BTreeMap<String, usize>, String> {
    let mut limits = BTreeMap::new();
    for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (engine, limit) = pair.split_once('=').ok_or_else(|| {
            format!("--max-agents expects engine=number, separated by commas, not {pair}")
        })?;
        let engine = engine.trim();
        let id = !engine.is_empty()
            && engine
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id {
            return Err(format!(
                "--max-agents: {engine} is not an engine id (codex, claude, opencode...)"
            ));
        }
        let limit = positive(limit.trim(), "--max-agents")? as usize;
        if limits.insert(engine.to_owned(), limit).is_some() {
            return Err(format!("--max-agents: {engine} given twice"));
        }
    }
    if limits.is_empty() {
        return Err("--max-agents expects engine=number, e.g. codex=2,claude=3".into());
    }
    Ok(limits)
}

/// The contract digest of each engine whose program the CLI weighs, the one orcharness-kernel-host's
/// registry declares: a local result is matched against it, and one of an engine without a
/// digest here validates nothing.
fn contract_digest(engine: &str) -> Option<String> {
    match engine {
        "codex" => Some(orcharness_kernel::codex::CONTRACT.digest()),
        "claude" => Some(orcharness_kernel::claude::CONTRACT.digest()),
        "opencode" => Some(orcharness_kernel::acp::opencode::CONTRACT.digest()),
        _ => None,
    }
}

fn positive(text: &str, name: &str) -> Result<u64, String> {
    text.parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{name} expects a positive integer, not {text}"))
}

/// A positive integer, or `off` for no cap at all.
fn cap(text: &str, name: &str) -> Result<Cap<u64>, String> {
    if text == "off" {
        return Ok(Cap::Off);
    }
    positive(text, name)
        .map(Cap::Set)
        .map_err(|_| format!("{name} expects a positive integer or off, not {text}"))
}

impl Options {
    /// A benchmark run: `bench` and `usecase`, or any run in the bench's container
    /// (`ORCHARNESS_KERNEL_SANDBOX=container`). Its kernel keeps the conditions the scores
    /// were measured in (`HarnessConfig::baseline`).
    pub fn benchmark(&self) -> bool {
        matches!(
            self.positional.first().map(String::as_str),
            Some("bench" | "usecase")
        ) || orcharness_kernel::sandbox::backend() == Some(orcharness_kernel::sandbox::CONTAINER)
    }

    /// Absolute: a relative path handed to a child (CODEX_HOME, a catalog) would be read
    /// from the child's own folder. Given absolute, it keeps its spelling; given relative,
    /// it is resolved as far as it exists, since a `..` it keeps may cross a folder the
    /// sandbox hides.
    pub fn data_dir(&self) -> PathBuf {
        let given = self.given_data_dir();
        match given.is_relative() {
            true => orcharness_kernel::sandbox::resolve_existing(&given).unwrap_or(given),
            false => given,
        }
    }

    /// `--data` as spelled: the local API's address is derived from it, as the app's
    /// host derives it from the same folder.
    fn given_data_dir(&self) -> PathBuf {
        self.data
            .clone()
            .unwrap_or_else(orcharness_kernel_platform::default_data_dir)
    }

    pub fn flags(&self) -> Result<Flags, String> {
        let env = std::env::var(flags::FLAGS_ENV).ok();
        let flags = Flags::load(&self.data_dir(), env.as_deref(), &self.flags)
            .map_err(|e| e.to_string())?;
        // A default a benchmark does not follow: how to propose a note would lengthen the
        // prompt its scores were measured with, in a data folder that holds none.
        let notes = flags::Flag::MemoryNotes;
        let chosen = flags.source(notes) != flags::Source::Default;
        Ok(match self.benchmark() && !chosen {
            true => flags.without(notes),
            false => flags,
        })
    }

    /// Claude Code's refusal fallback as the engine gets it and the bench reports it:
    /// `--claude-refusal-fallback` or the flag `claude.refusal_fallback`, either one.
    pub fn claude_refusal_fallback(&self) -> Result<bool, String> {
        Ok(self.claude_refusal_fallback || self.flags()?.on(flags::Flag::ClaudeRefusalFallback))
    }

    /// `--since` as a start time in ms since the epoch; `None` for `all`.
    pub fn since_ms(&self) -> Result<Option<i64>, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        analysis::window_start(self.since.as_deref().unwrap_or("24h"), now)
            .map_err(|e| format!("--since: {e}"))
    }

    pub fn socket(&self) -> PathBuf {
        self.socket
            .clone()
            .unwrap_or_else(|| orcharness_kernel_api::socket_path(&self.given_data_dir()))
    }

    pub fn codex(&self) -> Result<CodexConfig, String> {
        self.codex_program().map(|(config, ..)| config)
    }

    /// The compatibility manifest the app would use with the data directory of `--data`,
    /// read offline (`orcharness_kernel_core::compat::offline`): the embedded manifest with this
    /// machine's local contract results. Without `--data`, the embedded manifest alone, as
    /// before. What it ignored (a damaged validation file…) is said on stderr, once.
    pub fn compat(&self) -> Offline {
        static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let offline =
            orcharness_kernel_core::compat::offline(self.data.as_deref(), contract_digest);
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        for ignored in &offline.ignored {
            if !said.contains(ignored) {
                eprintln!("[orcharness] {ignored}");
                said.push(ignored.clone());
            }
        }
        offline
    }

    /// [`Self::codex`], the program chosen for it and the manifest it was weighed with: the
    /// machine's latest Codex when orcharness runs its version (`CodexConfig::on_machine`, the
    /// rule of the app, with [`Self::compat`]).
    pub fn codex_program(&self) -> Result<(CodexConfig, ProgramChoice, Offline), String> {
        if let Some(store) = &self.credentials {
            if !["keyring", "file", "auto"].contains(&store.as_str()) {
                return Err(format!("--credentials: keyring, file or auto, not {store}"));
            }
        }
        let sandbox = self.engine_sandbox(None)?;
        // Runs `--version` of the programs it weighs: after every check of the options.
        let compat = self.compat();
        let (mut config, program) = CodexConfig::on_machine(&self.data_dir(), &compat.manifest);
        if let Some(home) = &self.codex_home {
            config.codex_home = home.clone();
            // An existing home keeps its own credential store unless told otherwise.
            config.credentials_store = None;
        } else {
            // `codex-home`, else the CLI's login, as the app's default account.
            config = config.with_cli_login();
        }
        if let Some(store) = &self.credentials {
            config.credentials_store = Some(store.clone());
        }
        #[cfg(feature = "tbench")]
        if let Some(login) = &self.codex_login {
            config.given_login = Some(login.clone());
            config.cli_home = None;
        }
        config.model = self.model.clone();
        config.reasoning_effort = self.effort.clone();
        config.sandbox = sandbox;
        Ok((config, program, compat))
    }

    /// OpenCode as the CLI and the bench run it, the program chosen for it and the manifest
    /// it was weighed with: the machine's latest OpenCode when orcharness runs its version
    /// (`opencode::on_machine`, the rule of the app, with [`Self::compat`]).
    pub fn opencode_program(&self) -> (AcpConfig, ProgramChoice, Offline) {
        let compat = self.compat();
        let (config, program) =
            orcharness_kernel::acp::opencode::on_machine(&self.data_dir(), &compat.manifest);
        (config, program, compat)
    }

    /// Flag `engine.sandbox`: the engine reads the task worktrees and `folder` (a
    /// task `--in-place`), writes only its account directory (added by the engine crate).
    pub fn engine_sandbox(&self, folder: Option<&Path>) -> Result<Option<EngineSandbox>, String> {
        orcharness_kernel::engine::engine_sandbox(&self.data_dir(), &self.flags()?, folder)
            .map_err(|e| e.to_string())
    }

    pub fn claude_account(&self) -> Result<AccountId, String> {
        AccountId::parse_or_default(self.account.as_deref()).map_err(|e| e.to_string())
    }

    pub fn claude(&self) -> Result<ClaudeConfig, String> {
        let account = self.claude_account()?;
        let data_dir = self.data_dir();
        if self.claude_home.is_some() && self.account.is_some() {
            return Err("--claude-home and --account exclude each other".into());
        }
        let mut config = ClaudeConfig::for_account(&data_dir, &account);
        if let Some(home) = &self.claude_home {
            config.config_dir = home.clone();
        }
        // The default account, named or not, runs on the CLI's login while it has none of
        // its own, as the window's main instance and Codex's runs do (`for_account` keeps
        // that for the default account alone). A home the user named never does.
        if self.claude_home.is_some() {
            config.cli_fallback = None;
        }
        config.model = self.claude_model.clone();
        config.effort = self.claude_effort.clone();
        config.refusal_fallback = self.claude_refusal_fallback()?;
        config.prompt_cache_ttl = self.claude_cache_ttl();
        config.sandbox = self.engine_sandbox(None)?;
        if self.claude_api_key_file.is_some() || self.claude_oauth_token_file.is_some() {
            config.secret_env = self.claude_secret_env()?;
        }
        Ok(config)
    }

    /// Reads the secret files of `--claude-api-key-file`, `--claude-oauth-token-file` and
    /// `--codex-login-file` once,
    /// before any thread, and deletes each at once: nothing a kernel or another process of
    /// the trial starts later can read them, and no secret ever travels in an environment
    /// or on a command line. A file that cannot be deleted stops the command. An expired
    /// ChatGPT token is refused here: nothing can renew it.
    #[cfg(feature = "tbench")]
    pub fn take_bench_secrets(&mut self) -> Result<(), String> {
        if let Some(path) = &self.claude_api_key_file {
            let value = take_secret_file("--claude-api-key-file", path)?;
            if value.starts_with(OAUTH_TOKEN_PREFIX) {
                return Err(
                    "--claude-api-key-file: the file holds an OAuth token, not an API key".into(),
                );
            }
            self.claude_api_key = Some(SecretValue::new(value));
        }
        if let Some(path) = &self.claude_oauth_token_file {
            let value = take_secret_file("--claude-oauth-token-file", path)?;
            if !value.starts_with(OAUTH_TOKEN_PREFIX) {
                return Err(format!(
                    "--claude-oauth-token-file: the file does not hold a claude setup-token token ({OAUTH_TOKEN_PREFIX}...)"
                ));
            }
            self.claude_oauth_token = Some(SecretValue::new(value));
        }
        if let Some(path) = &self.codex_login_file {
            let text = take_secret_file("--codex-login-file", path)?;
            let login = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|login| {
                    let field = |key: &str| {
                        Some(login.get(key)?.as_str()?.trim().to_owned()).filter(|v| !v.is_empty())
                    };
                    Some(orcharness_kernel::codex::auth::GivenLogin {
                        access_token: field("access_token")?,
                        account_id: field("account_id")?,
                    })
                })
                .ok_or(
                    "--codex-login-file: JSON expected with non-empty access_token and account_id",
                )?;
            if login.expiry().is_none() {
                return Err(
                    "--codex-login-file: expiration du jeton ChatGPT absente ou illisible".into(),
                );
            }
            if login.expires_within(Duration::ZERO) {
                return Err(format!(
                    "--codex-login-file: jeton ChatGPT expiré ({})",
                    orcharness_kernel::codex::auth::GIVEN_LOGIN_EXPIRED
                ));
            }
            self.codex_login = Some(login);
        }
        Ok(())
    }

    /// The access token of `--codex-login-file`, to be masked in the task like a key.
    pub fn codex_secret(&self) -> Option<(String, SecretValue)> {
        #[cfg(feature = "tbench")]
        if let Some(login) = &self.codex_login {
            return Some((
                "--codex-login-file".into(),
                SecretValue::new(login.access_token.clone()),
            ));
        }
        None
    }

    /// Every bench secret this command holds, for [`crate::redact`].
    #[cfg(feature = "tbench")]
    pub fn bench_secrets(&self) -> Vec<String> {
        let secrets = [&self.claude_api_key, &self.claude_oauth_token];
        let mut secrets: Vec<String> = secrets
            .into_iter()
            .flatten()
            .map(|secret| secret.expose().to_owned())
            .collect();
        secrets.extend(self.codex_login.iter().map(|l| l.access_token.clone()));
        secrets
    }

    /// The key of `--claude-api-key-file`, kept in memory only: set last on Claude Code's
    /// cleaned environment as [`orcharness_kernel::claude::API_KEY_ENV`] and masked in the
    /// task ([`crate::engines::mask_api_key`]). Never an OAuth token outside the bench
    /// binary: the engine crate of a default build refuses any other variable. In the
    /// bench binary, the token of `--claude-oauth-token-file` goes the same way as
    /// `orcharness_kernel::claude::OAUTH_TOKEN_ENV`.
    pub fn claude_secret_env(&self) -> Result<SecretEnv, String> {
        #[cfg(feature = "tbench")]
        if self.claude_oauth_token_file.is_some() {
            let token = self
                .claude_oauth_token
                .clone()
                .ok_or("--claude-oauth-token-file: token not read")?;
            return Ok(SecretEnv::new(vec![(
                orcharness_kernel::claude::OAUTH_TOKEN_ENV.to_owned(),
                token,
            )]));
        }
        if self.claude_api_key_file.is_none() {
            return Ok(SecretEnv::default());
        }
        let key = self
            .claude_api_key
            .clone()
            .ok_or("--claude-api-key-file: key not read")?;
        Ok(SecretEnv::new(vec![(
            orcharness_kernel::claude::API_KEY_ENV.to_owned(),
            key,
        )]))
    }

    /// Refuses the benchmark options this binary or this combination cannot honour,
    /// before anything starts.
    fn check_bench_options(&self) -> Result<(), String> {
        if self.workers && !cfg!(feature = "orchestration") {
            return Err("--workers: binary built without the `orchestration` feature (neither workers nor plans)".into());
        }
        if self.workers && self.in_place {
            return Err("--workers needs a git worktree, which --in-place does not have: a worker starts from a copy of the repository".into());
        }
        if self.claude_api_key_file.is_some() {
            if !cfg!(feature = "tbench") {
                return Err(
                    "--claude-api-key-file: bench binary only (built with --features tbench)"
                        .into(),
                );
            }
            if self.account.as_deref() == Some("cli") {
                return Err("--claude-api-key-file does not go with --account cli: an API key replaces the login".into());
            }
        }
        if self.claude_oauth_token_file.is_some() {
            if !cfg!(feature = "tbench") {
                return Err("--claude-oauth-token-file: bench binary only (built with --features tbench); orcharness never takes a Claude token".into());
            }
            if self.account.as_deref() == Some("cli") {
                return Err("--claude-oauth-token-file does not go with --account cli: the token replaces the login".into());
            }
            if self.claude_api_key_file.is_some() {
                return Err("--claude-api-key-file and --claude-oauth-token-file exclude each other: one identity only for Claude Code".into());
            }
        }
        if self.codex_login_file.is_some() && !cfg!(feature = "tbench") {
            return Err(
                "--codex-login-file: bench binary only (built with --features tbench)".into(),
            );
        }
        Ok(())
    }

    /// `--workers` serves the engines whose model acts through orcharness's tools only.
    pub fn check_workers(&self, kinds: &[EngineKind]) -> Result<(), String> {
        let orcharness =
            |k: &EngineKind| matches!(k, EngineKind::Orcharness | EngineKind::OrcharnessClaude);
        if self.workers && !kinds.iter().all(orcharness) {
            return Err("--workers only works with codex@orcharness or claude@orcharness".into());
        }
        Ok(())
    }

    /// What `task.created` journals of this command beyond its flags (`runOptions`):
    /// names only, never a value.
    pub fn run_options(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut options = serde_json::Map::new();
        if self.workers {
            options.insert("workers".into(), true.into());
        }
        if self.claude_api_key_file.is_some() {
            options.insert("claudeApiKeyFile".into(), true.into());
        }
        if self.claude_oauth_token_file.is_some() {
            options.insert("claudeOauthTokenFile".into(), true.into());
        }
        if self.codex_login_file.is_some() {
            options.insert("codexLoginFile".into(), true.into());
        }
        options
    }

    /// claude@orcharness: 5-minute cache when no human answers (`--yes`): requests
    /// follow each other and the write costs 1.25× instead of 2× (−13 % on
    /// `pnl-long`, same speed). With a human, a pause over 5 minutes would
    /// write the whole context again: Claude Code's 1 hour stays.
    pub fn claude_cache_ttl(&self) -> Option<CacheTtl> {
        self.claude_cache_ttl
            .or(self.yes.then_some(CacheTtl::FiveMinutes))
    }

    pub fn kind(&self) -> Result<EngineKind, String> {
        self.engine
            .as_deref()
            .map_or(Ok(EngineKind::Orcharness), EngineKind::parse)
    }

    pub fn bench_kinds(&self) -> Result<Vec<EngineKind>, String> {
        match &self.engines {
            None => Ok(ALL_ENGINES.to_vec()),
            Some(list) => list
                .split(',')
                .map(|n| EngineKind::parse(n.trim()))
                .collect(),
        }
    }

    pub fn bench_dir(&self) -> PathBuf {
        self.bench_dir.clone().unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .join("apps")
                .join("inspector")
                .join("runs")
        })
    }

    pub fn cases_dir(&self) -> PathBuf {
        self.cases.clone().unwrap_or_else(bundled_cases_dir)
    }

    /// `--turn-timeout <s>`: the engine's own time from the prompt and from each tool
    /// result, as the host's `TURN_TIMEOUT` (`orcharness-kernel-host/src/engines.rs`), whose 900 s
    /// it shares; no reason for that value is written here, it was already in the snapshot
    /// imported at the extraction (commit 9e2372e). Once spent, a turn whose model still
    /// writes goes on until `ACTIVITY_WINDOW` (300 s, `orcharness-kernel-core/src/engine.rs`, no
    /// option) passes without it, at most four times this timeout, as there. At expiry the turn fails as there; the CLI
    /// does not start the engine again.
    pub fn turn_timeout(&self) -> Duration {
        Duration::from_secs(self.turn_timeout.unwrap_or(900))
    }

    /// A cell is interrupted after this long (60 s by default).
    pub fn cell_timeout(&self) -> Duration {
        Duration::from_secs(self.cell_timeout.unwrap_or(60))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A1, C9: `bench` and `usecase` keep the kernel of their scores; an ordinary run does
    /// not (outside the bench's container).
    /// Its prompt is the one its scores were measured with, unless the measure is about them.
    #[test]
    fn a_benchmark_leaves_the_notes_off_unless_it_names_them() {
        let dir = tempfile::tempdir().unwrap();
        let on = |command: &str, flag: Option<&str>| {
            let options = Options {
                positional: vec![command.to_owned()],
                data: Some(dir.path().to_path_buf()),
                flags: flag.into_iter().map(str::to_owned).collect(),
                ..Options::default()
            };
            options.flags().unwrap().on(flags::Flag::MemoryNotes)
        };
        if orcharness_kernel::sandbox::backend() != Some(orcharness_kernel::sandbox::CONTAINER) {
            assert!(on("run", None) && !on("run", Some("memory.notes=off")));
        }
        assert!(!on("bench", None) && !on("usecase", None));
        assert!(on("bench", Some("memory.notes=on")));
    }

    #[test]
    fn a_benchmark_command_runs_on_the_baseline() {
        let options = |words: &[&str]| Options {
            positional: words.iter().map(|w| (*w).to_owned()).collect(),
            ..Options::default()
        };
        assert!(options(&["bench", "all"]).benchmark());
        assert!(options(&["usecase", "api"]).benchmark());
        if orcharness_kernel::sandbox::backend() != Some(orcharness_kernel::sandbox::CONTAINER) {
            assert!(!options(&["run", ".", "go"]).benchmark());
        }
    }

    /// The CLI reads the app's word offline from `--data` alone: a local result counts when
    /// its digest is this build's adapter of the same engine, and the compatibility cache
    /// older builds kept there is not read.
    #[test]
    fn the_cli_weighs_programs_with_the_manifest_of_its_data_directory_only() {
        use orcharness_kernel_core::compat::validation::{platform, Validation, FILE};
        use orcharness_kernel_core::compat::Status;
        let status = |options: &Options, engine: &str, version: &str| {
            options
                .compat()
                .manifest
                .resolve(engine, engine, Some(version))
                .status
        };
        let dir = tempfile::tempdir().unwrap();
        let stale = serde_json::json!({ "checkedAtMs": 1, "manifest": { "version": 2, "compatibility": [
            { "engine": "codex", "orcharnessRange": ">=0.0.0",
              "ranges": [{ "range": "=0.170.0", "status": "unsupported" }] }] } });
        std::fs::write(dir.path().join("compat-manifest.json"), stale.to_string()).unwrap();
        let validation = |engine: &str, version: &str, contract: String| Validation {
            engine: engine.into(),
            version: version.into(),
            contract,
            platform: platform(),
        };
        let opencode = || orcharness_kernel::acp::opencode::CONTRACT.digest();
        std::fs::write(
            dir.path().join(FILE),
            serde_json::to_vec(&[
                validation("opencode", "2.2.9", opencode()),
                // Another engine's digest: nothing.
                validation("codex", "0.171.0", opencode()),
            ])
            .unwrap(),
        )
        .unwrap();
        let given = Options {
            data: Some(dir.path().to_path_buf()),
            ..Options::default()
        };
        assert!(given.compat().ignored.is_empty());
        assert_eq!(status(&given, "codex", "0.170.0"), Status::Unknown);
        assert_eq!(status(&given, "opencode", "2.2.9"), Status::Supported);
        assert_eq!(status(&given, "codex", "0.171.0"), Status::Unknown);
        // Without `--data`: the embedded manifest alone, as before.
        let default = Options::default().compat();
        assert!(default.ignored.is_empty());
        assert_eq!(
            default.manifest,
            orcharness_kernel_core::compat::Manifest::embedded()
        );
    }

    #[test]
    fn orcharness_kernel_claude_caches_for_5_minutes_only_when_no_human_answers() {
        let mut options = Options::default();
        assert_eq!(options.claude_cache_ttl(), None);
        options.yes = true;
        assert_eq!(options.claude_cache_ttl(), Some(CacheTtl::FiveMinutes));
        options.claude_cache_ttl = Some(CacheTtl::OneHour);
        assert_eq!(options.claude_cache_ttl(), Some(CacheTtl::OneHour));
    }

    #[test]
    fn workers_are_refused_in_place_and_without_orchestration() {
        let workers = Options {
            workers: true,
            ..Options::default()
        };
        assert_eq!(
            workers.check_bench_options().is_ok(),
            cfg!(feature = "orchestration")
        );
        let in_place = Options {
            in_place: true,
            ..workers
        };
        assert!(in_place.check_bench_options().is_err());
        assert!(Options::default().check_bench_options().is_ok());
    }

    /// Bench binary: the API key comes from a file deleted at once, kept in memory only, never
    /// with the CLI's login; an OAuth token there is refused, never shown.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_cli_takes_an_api_key_from_a_file_once() {
        let (_dir, path) = secret_file("sk-ant-test-0123456789abcdef\n");
        let file = path.to_str().unwrap();
        assert!(parse(&["run", "--claude-api-key-file", file, "--account", "cli"]).is_err());
        assert!(path.exists(), "refused before it was read");
        let options = parse(&["run", "--claude-api-key-file", file]).unwrap();
        assert!(!path.exists());
        assert_eq!(options.run_options()["claudeApiKeyFile"], true);
        let secret = options.claude_secret_env().unwrap();
        assert_eq!(secret.names(), ["ANTHROPIC_API_KEY"]);
        assert!(!format!("{secret:?} {:?}", options.claude_api_key).contains("sk-ant"));
        assert!(Options::default().claude_secret_env().unwrap().is_empty());
        let (_dir, path) = secret_file("sk-ant-oat01-FAKE");
        let error = parse(&["run", "--claude-api-key-file", path.to_str().unwrap()])
            .err()
            .unwrap();
        assert!(!error.contains("FAKE"), "{error}");
        assert!(!path.exists());
    }

    /// `--data "$ORCHARNESS_KERNEL_DATA"` with the variable unset in this terminal: refused,
    /// never the data put in the current folder.
    #[test]
    fn an_empty_data_folder_is_refused() {
        let parse = |args: &[&str]| parse_from(args.iter().map(|a| a.to_string()));
        for empty in ["", "  "] {
            let error = parse(&["--data", empty, "login"]).map(drop).unwrap_err();
            assert!(error.contains("--data empty"), "{error}");
        }
        assert!(parse(&["--data", "/srv/orcharness", "login"]).is_ok());
    }

    /// `--data state/data`: what reaches a child is absolute, the local API's address is
    /// the one the app's host derives from the same spelling.
    #[test]
    fn a_relative_data_folder_is_absolute_for_children_and_spelled_for_the_api() {
        let parse = |args: &[&str]| parse_from(args.iter().map(|a| a.to_string()));
        let options = parse(&["--data", "state/data", "login"]).unwrap();
        let data = options.data_dir();
        assert!(data.is_absolute(), "{data:?}");
        assert!(data.ends_with("state/data"), "{data:?}");
        assert_eq!(
            options.socket(),
            orcharness_kernel_api::socket_path(Path::new("state/data"))
        );
    }

    #[test]
    fn a_consigne_file_is_for_run_only() {
        let parse = |args: &[&str]| parse_from(args.iter().map(|a| a.to_string()));
        let options = parse(&[
            "run",
            "/repo",
            "--consigne-file",
            "/tmp/a.md",
            "--consigne-file",
            "/tmp/b.md",
        ])
        .unwrap();
        assert_eq!(
            options.consigne_files,
            [PathBuf::from("/tmp/a.md"), PathBuf::from("/tmp/b.md")]
        );
        assert_eq!(options.positional, ["run", "/repo"]);
        let Err(error) = parse(&["usecase", "bug", "--consigne-file", "/tmp/a.md"]) else {
            panic!("--consigne-file accepted outside run");
        };
        assert!(error.contains("only works with run"), "{error}");
        assert!(parse(&["run", "/repo", "--consigne-file"]).is_err());
    }

    fn parse(args: &[&str]) -> Result<Options, String> {
        parse_from(args.iter().map(|a| a.to_string()))
    }

    #[test]
    fn code_mode_is_an_explicit_kernel_run_option() {
        assert!(!parse(&["run", "/repo", "prompt"]).unwrap().code_mode);
        assert!(
            parse(&["run", "/repo", "--code-mode", "prompt"])
                .unwrap()
                .code_mode
        );
        assert!(parse(&[
            "run",
            "/repo",
            "--engine",
            "codex@natif",
            "--code-mode",
            "prompt"
        ])
        .is_err());
        assert!(parse(&["bench", "--code-mode"]).is_err());
    }

    /// A run on the default account, `--account default` or nothing, may borrow the CLI's
    /// login while that account has none; another account, the CLI's own or a home named
    /// never falls back on it.
    #[test]
    fn only_the_default_account_of_a_run_falls_back_on_the_cli_login() {
        use orcharness_kernel::claude::accounts::CLI_UNCONFINABLE;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_str().unwrap();
        let home = dir.path().join("home");
        let home = home.to_str().unwrap();
        for (asked, expected) in [
            (&[][..], true),
            (&["--account", "default"][..], true),
            (&["--account", "travail-1"][..], false),
            (&["--account", "cli"][..], false),
            (&["--claude-home", home][..], false),
        ] {
            // Where the engine sandbox cannot hold that login, only without it.
            for sandbox in ["engine.sandbox=off", "engine.sandbox=on"] {
                let mut args = vec!["--data", data, "--flag", sandbox, "run"];
                args.extend_from_slice(asked);
                let config = parse(&args).unwrap().claude().unwrap();
                let expected = expected && !(CLI_UNCONFINABLE && config.sandbox.is_some());
                assert_eq!(
                    config.on_cli_login().is_some(),
                    expected,
                    "{asked:?}, {sandbox}"
                );
            }
        }
    }

    /// A bench secret file, in a directory of its own.
    fn secret_file(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("secret");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    /// The product rule holds in a build for the user: the options are refused before
    /// anything reads (or deletes) the file, and no token can come out of the options.
    #[cfg(not(feature = "tbench"))]
    #[test]
    fn the_default_cli_never_takes_a_bench_secret_file() {
        for (option, text) in [
            ("--claude-api-key-file", "sk-ant-api03-FAKE"),
            ("--claude-oauth-token-file", "sk-ant-oat01-FAKE"),
            (
                "--codex-login-file",
                r#"{"access_token":"t","account_id":"a"}"#,
            ),
        ] {
            let (_dir, path) = secret_file(text);
            let error = parse(&["run", option, path.to_str().unwrap()])
                .err()
                .unwrap();
            assert!(error.contains("bench binary only"), "{error}");
            assert!(path.exists(), "{option}: the file was touched");
        }
        let options = Options {
            claude_oauth_token_file: Some("/nowhere".into()),
            ..Options::default()
        };
        assert!(options.claude_secret_env().unwrap().is_empty());
        assert!(options.codex_secret().is_none());
    }

    /// Bench binary: the token is read once, its file deleted, handed to Claude Code under
    /// its own name; never with a key or the CLI's login.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_cli_takes_the_operators_oauth_token_from_a_file_once() {
        let (_dir, path) = secret_file("sk-ant-oat01-FAKE\n");
        let file = path.to_str().unwrap();
        assert!(parse(&["run", "--claude-oauth-token-file", file, "--account", "cli"]).is_err());
        assert!(parse(&[
            "run",
            "--claude-oauth-token-file",
            file,
            "--claude-api-key-file",
            file
        ])
        .is_err());
        assert!(path.exists(), "refused before it was read");
        let options = parse(&["run", "--claude-oauth-token-file", file]).unwrap();
        assert!(!path.exists());
        assert_eq!(options.run_options()["claudeOauthTokenFile"], true);
        let secret = options.claude_secret_env().unwrap();
        assert_eq!(secret.names(), ["CLAUDE_CODE_OAUTH_TOKEN"]);
        assert!(!format!("{secret:?} {:?}", options.claude_oauth_token).contains("FAKE"));
        assert_eq!(options.bench_secrets(), ["sk-ant-oat01-FAKE"]);
        // An API key in the token's file: refused, deleted, never shown.
        let (_dir, path) = secret_file("sk-ant-api03-FAKE");
        let error = parse(&["run", "--claude-oauth-token-file", path.to_str().unwrap()])
            .err()
            .unwrap();
        assert!(!error.contains("FAKE"), "{error}");
        assert!(!path.exists());
        // A file that cannot be deleted stops the command.
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("secret");
        std::fs::write(&locked, "sk-ant-oat01-FAKE").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
        let refused = parse(&["run", "--claude-oauth-token-file", locked.to_str().unwrap()]);
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root deletes anyway: the refusal is only observable as another user.
        if locked.exists() {
            let error = refused.err().unwrap();
            assert!(error.contains("not deleted"), "{error}");
        }
    }

    /// Bench binary: the ChatGPT token and its account come from a file deleted at once, are
    /// lent to Codex and masked; an expired token is refused with its reason, never shown.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_cli_takes_a_codex_login_from_a_file_once() {
        let token = "eyJhbGciOiJub25lIn0.eyJleHAiOjk5OTk5OTk5OTl9.FAKE";
        let (_dir, path) = secret_file(&format!(
            r#"{{"access_token":"{token}","account_id":"acct-fake"}}"#
        ));
        let options = parse(&["run", "--codex-login-file", path.to_str().unwrap()]).unwrap();
        assert!(!path.exists());
        assert_eq!(options.run_options()["codexLoginFile"], true);
        let (source, secret) = options.codex_secret().unwrap();
        assert_eq!(source, "--codex-login-file");
        assert_eq!(secret.expose(), token);
        assert!(!format!("{secret:?} {:?}", options.codex_login).contains("FAKE"));
        assert_eq!(
            options.codex_login.as_ref().unwrap().account_id,
            "acct-fake"
        );
        assert_eq!(options.bench_secrets(), [token]);
        for text in [
            r#"{"access_token":"eyJhbGciOiJub25lIn0.eyJleHAiOjF9.FAKE","account_id":"a"}"#,
            r#"{"access_token":"FAKE"}"#,
            "FAKE",
        ] {
            let (_dir, path) = secret_file(text);
            let error = parse(&["run", "--codex-login-file", path.to_str().unwrap()])
                .err()
                .unwrap();
            assert!(!error.contains("FAKE"), "{error}");
            assert!(!path.exists());
        }
        let (_dir, path) = secret_file(
            r#"{"access_token":"eyJhbGciOiJub25lIn0.eyJleHAiOjF9.FAKE","account_id":"a"}"#,
        );
        let error = parse(&["run", "--codex-login-file", path.to_str().unwrap()])
            .err()
            .unwrap();
        assert!(error.contains("ChatGPT access token expired"), "{error}");
    }

    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_refuses_a_lent_token_without_an_integer_expiry() {
        for payload in ["eyJleHAiOjEuNX0", "e30"] {
            let (_dir, path) = secret_file(&format!(
                r#"{{"access_token":"eyJhbGciOiJub25lIn0.{payload}.FAKE","account_id":"a"}}"#
            ));
            let error = parse(&["run", "--codex-login-file", path.to_str().unwrap()])
                .err()
                .unwrap();
            assert!(error.contains("expiration du jeton ChatGPT absente ou illisible"));
            assert!(!error.contains("FAKE"));
            assert!(!path.exists());
        }
    }

    /// The engine (`claude()`) and the bench's record (`claude_refusal_fallback()`) read the
    /// same value whichever way the fallback is asked for: the option, the flag, or neither.
    #[test]
    fn the_engine_and_the_bench_record_agree_on_the_refusal_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().to_str().unwrap();
        for (asked, expected) in [
            (&["--claude-refusal-fallback"][..], true),
            (&["--flag", "claude.refusal_fallback=on"][..], true),
            (&[][..], false),
        ] {
            let mut args = vec!["--data", data, "bench"];
            args.extend_from_slice(asked);
            let options = parse_from(args.iter().map(|a| a.to_string())).unwrap();
            assert_eq!(options.claude_refusal_fallback(), Ok(expected), "{asked:?}");
            assert_eq!(
                options.claude().unwrap().refusal_fallback,
                expected,
                "{asked:?}"
            );
        }
    }
}
