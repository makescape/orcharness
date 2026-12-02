//! Command-line options and what they resolve to (data directory, engine
//! configurations, windows, sockets).
use crate::engines::{EngineKind, ALL_ENGINES};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use termorcharness::acp::AcpConfig;
use termorcharness::analysis;
use termorcharness::claude::accounts::AccountId;
use termorcharness::claude::{CacheTtl, ClaudeConfig};
use termorcharness::codex::{CodexConfig, EngineSandbox, ProgramChoice};
use termorcharness::flags::{self, Flags};
use termorcharness::harness::Budget;
use termorcharness::kernel::Cap;
use termorcharness::mcp::ServerSpec;
use termorcharness::permissions::Scope;
use termorcharness::usecase::bundled_cases_dir;
use termorcharness_core::compat::Offline;
use termorcharness_core::engine_env::{SecretEnv, SecretValue};

#[derive(Clone, Default)]
pub struct Options {
    pub yes: bool,
    /// Reads the user's rule files, termorcharness's and each agent's own, as Codescape does.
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
    /// `--claude-api-key-env`: the variable of this process holding the API key
    /// claude@termorcharness runs on. Bench binary only (`tbench`): the default CLI never
    /// takes a key from its environment.
    pub claude_api_key_env: Option<String>,
    /// Its value, taken once at start ([`Options::take_api_key`]).
    pub claude_api_key: Option<SecretValue>,
    /// `--claude-oauth-token-env`: the variable of this process holding the Claude Code
    /// OAuth token (the operator's `claude setup-token`) claude@termorcharness runs on instead
    /// of an API key. Bench binary only (`tbench`): the default CLI refuses the option
    /// and has no code that reads such a token.
    pub claude_oauth_token_env: Option<String>,
    /// Its value, taken once at start ([`Options::take_oauth_token`]).
    #[cfg(feature = "tbench")]
    pub claude_oauth_token: Option<SecretValue>,
    /// `--codex-access-token-env` and `--codex-account-id-env`: the variables of this process
    /// holding a ChatGPT access token and its account id, codex@termorcharness's login without
    /// its refresh token (the bench's trial container never gets `auth.json`). Bench binary
    /// only (`tbench`): the default CLI refuses both options.
    pub codex_access_token_env: Option<String>,
    pub codex_account_id_env: Option<String>,
    /// Their values, taken once at start ([`Options::take_codex_login`]).
    #[cfg(feature = "tbench")]
    pub codex_login: Option<termorcharness::codex::auth::CliLogin>,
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
    /// `task publish`: the branch is `termorcharness/<branch>`, and the commit message.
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
        let mut value = |name: &str| {
            args.next()
                .ok_or_else(|| format!("{name} attend une valeur"))
        };
        match arg.as_str() {
            "--yes" => options.yes = true,
            "--user-rules" => options.user_rules = true,
            "--with-conflicts" => options.with_conflicts = true,
            "--allow-tainted" => options.allow_tainted = true,
            "--grant" => {
                let text = value("--grant")?;
                options.grant = Some(
                    Scope::parse(&text)
                        .ok_or_else(|| format!("--grant attend once, turn ou task, pas {text}"))?,
                );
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
                        .ok_or("--goal-max-continuations attend un entier positif")?,
                )
            }
            "--goal-max-minutes" => {
                options.goal_max_minutes = Some(
                    value("--goal-max-minutes")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--goal-max-minutes attend un entier positif")?,
                )
            }
            "--goal-max-tokens" => {
                options.goal_max_tokens = Some(
                    value("--goal-max-tokens")?
                        .parse()
                        .ok()
                        .filter(|n| *n > 0)
                        .ok_or("--goal-max-tokens attend un entier positif")?,
                )
            }
            "--background-wait" => {
                options.background_wait = Some(
                    value("--background-wait")?
                        .parse()
                        .ok()
                        .filter(|minutes| *minutes <= 24 * 60)
                        .ok_or("--background-wait attend un nombre de minutes, de 0 à 1440")?,
                )
            }
            "--mcp" => {
                let spec = ServerSpec::parse(&value("--mcp")?)?;
                if options.mcp.iter().any(|s| s.name == spec.name) {
                    return Err(format!("--mcp : serveur {} donné deux fois", spec.name));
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
                options.after =
                    Some(text.parse().map_err(|_| {
                        format!("--after attend un numéro d'événement, pas {text}")
                    })?);
            }
            "--device" => options.device = true,
            "--model" => options.model = Some(value("--model")?),
            "--claude-effort" => {
                let effort = value("--claude-effort")?;
                if !EFFORTS.contains(&effort.as_str()) {
                    return Err(format!("effort Claude inconnu : {effort}"));
                }
                options.claude_effort = Some(effort);
            }
            "--effort" => {
                let effort = value("--effort")?;
                if !EFFORTS.contains(&effort.as_str()) {
                    return Err(format!(
                        "--effort attend {}, pas {effort}",
                        EFFORTS.join(", ")
                    ));
                }
                options.effort = Some(effort);
            }
            "--data" => options.data = Some(value("--data")?.into()),
            "--codex-home" => options.codex_home = Some(value("--codex-home")?.into()),
            "--credentials" => options.credentials = Some(value("--credentials")?),
            "--turn-timeout" => {
                options.turn_timeout = Some(
                    value("--turn-timeout")?
                        .parse()
                        .map_err(|_| "--turn-timeout attend des secondes")?,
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
                        format!("--budget-usd attend un montant positif en dollars, pas {text}")
                    })?;
                options.budget.usd = Some(usd);
            }
            "--max-agents" => options.max_agents = max_agents(&value("--max-agents")?)?,
            "--in-place" => options.in_place = true,
            "--workers" => options.workers = true,
            "--claude-api-key-env" => {
                options.claude_api_key_env = Some(value("--claude-api-key-env")?)
            }
            "--claude-oauth-token-env" => {
                options.claude_oauth_token_env = Some(value("--claude-oauth-token-env")?)
            }
            "--codex-access-token-env" => {
                options.codex_access_token_env = Some(value("--codex-access-token-env")?)
            }
            "--codex-account-id-env" => {
                options.codex_account_id_env = Some(value("--codex-account-id-env")?)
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
                        .ok_or("--repeat attend un entier positif")?,
                )
            }
            "-h" | "--help" => options.positional = vec!["help".into()],
            flag if flag.starts_with("--") => return Err(format!("option inconnue : {flag}")),
            _ => options.positional.push(arg),
        }
    }
    if !options.consigne_files.is_empty()
        && options.positional.first().map(String::as_str) != Some("run")
    {
        return Err("--consigne-file ne sert qu'avec run".into());
    }
    if options.background_wait.is_some()
        && options.positional.first().map(String::as_str) != Some("run")
    {
        return Err("--background-wait ne sert qu'avec run".into());
    }
    if options.goal && options.positional.first().map(String::as_str) != Some("run") {
        return Err("--goal ne sert qu'avec run".into());
    }
    if !options.goal
        && (!options.goal_checks.is_empty()
            || options.goal_max_continuations.is_some()
            || options.goal_max_minutes.is_some()
            || options.goal_max_tokens.is_some())
    {
        return Err("--goal-check et --goal-max-* ne servent qu'avec --goal".into());
    }
    if options.grant.is_some() && !options.yes {
        return Err("--grant ne sert qu'avec --yes (sinon, répondre t ou T à la carte)".into());
    }
    options.check_bench_options()?;
    options.take_api_key()?;
    #[cfg(feature = "tbench")]
    options.take_oauth_token()?;
    #[cfg(feature = "tbench")]
    options.take_codex_login()?;
    Ok(options)
}

/// What `claude setup-token` prints: a Claude Code OAuth token, never an API key.
const OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat";

/// A variable name for `--claude-api-key-env`, `--claude-oauth-token-env`,
/// `--codex-access-token-env` and `--codex-account-id-env`.
fn check_variable_name(option: &str, name: &str) -> Result<(), String> {
    let valid = !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "{option} attend un nom de variable (A-Z, 0-9, _), pas {name}"
        ))
    }
}

/// Reasoning efforts Codex accepts for `model_reasoning_effort`.
const EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

/// `codex=2,claude=3`: turns of each engine (registry id) that may run at once.
fn max_agents(text: &str) -> Result<BTreeMap<String, usize>, String> {
    let mut limits = BTreeMap::new();
    for pair in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (engine, limit) = pair.split_once('=').ok_or_else(|| {
            format!("--max-agents attend moteur=nombre, séparés par des virgules, pas {pair}")
        })?;
        let engine = engine.trim();
        let id = !engine.is_empty()
            && engine
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !id {
            return Err(format!("--max-agents : {engine} n'est pas un identifiant de moteur (codex, claude, opencode…)"));
        }
        let limit = positive(limit.trim(), "--max-agents")? as usize;
        if limits.insert(engine.to_owned(), limit).is_some() {
            return Err(format!("--max-agents : {engine} donné deux fois"));
        }
    }
    if limits.is_empty() {
        return Err("--max-agents attend moteur=nombre, ex. codex=2,claude=3".into());
    }
    Ok(limits)
}

/// The contract digest of each engine whose program the CLI weighs, the one termorcharness-host's
/// registry declares: a local result is matched against it, and one of an engine without a
/// digest here validates nothing.
fn contract_digest(engine: &str) -> Option<String> {
    match engine {
        "codex" => Some(termorcharness::codex::CONTRACT.digest()),
        "claude" => Some(termorcharness::claude::CONTRACT.digest()),
        "opencode" => Some(termorcharness::acp::opencode::CONTRACT.digest()),
        _ => None,
    }
}

fn positive(text: &str, name: &str) -> Result<u64, String> {
    text.parse()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("{name} attend un entier positif, pas {text}"))
}

/// A positive integer, or `off` for no cap at all.
fn cap(text: &str, name: &str) -> Result<Cap<u64>, String> {
    if text == "off" {
        return Ok(Cap::Off);
    }
    positive(text, name)
        .map(Cap::Set)
        .map_err(|_| format!("{name} attend un entier positif ou off, pas {text}"))
}

impl Options {
    pub fn data_dir(&self) -> PathBuf {
        self.data
            .clone()
            .unwrap_or_else(termorcharness_platform::default_data_dir)
    }

    pub fn flags(&self) -> Result<Flags, String> {
        let env = std::env::var(flags::FLAGS_ENV).ok();
        Flags::load(&self.data_dir(), env.as_deref(), &self.flags).map_err(|e| e.to_string())
    }

    /// `--since` as a start time in ms since the epoch; `None` for `all`.
    pub fn since_ms(&self) -> Result<Option<i64>, String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as i64);
        analysis::window_start(self.since.as_deref().unwrap_or("24h"), now)
            .map_err(|e| format!("--since : {e}"))
    }

    pub fn socket(&self) -> PathBuf {
        self.socket
            .clone()
            .unwrap_or_else(|| termorcharness_api::socket_path(&self.data_dir()))
    }

    pub fn codex(&self) -> Result<CodexConfig, String> {
        self.codex_program().map(|(config, ..)| config)
    }

    /// The compatibility manifest the app would use with the data directory of `--data`,
    /// read offline (`termorcharness_core::compat::offline`): the cache termorcharness-host keeps there,
    /// which restricts the embedded manifest and never widens it, and this machine's local
    /// contract results. Without `--data`, the embedded manifest alone, as before. What it
    /// ignored (a damaged cache…) is said on stderr, once.
    pub fn compat(&self) -> Offline {
        static SAID: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
        let offline = termorcharness_core::compat::offline(self.data.as_deref(), contract_digest);
        let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
        for ignored in &offline.ignored {
            if !said.contains(ignored) {
                eprintln!("[termorcharness] {ignored}");
                said.push(ignored.clone());
            }
        }
        offline
    }

    /// [`Self::codex`], the program chosen for it and the manifest it was weighed with: the
    /// machine's latest Codex when termorcharness runs its version (`CodexConfig::on_machine`, the
    /// rule of the app, with [`Self::compat`]).
    pub fn codex_program(&self) -> Result<(CodexConfig, ProgramChoice, Offline), String> {
        if let Some(store) = &self.credentials {
            if !["keyring", "file", "auto"].contains(&store.as_str()) {
                return Err(format!(
                    "--credentials : keyring, file ou auto, pas {store}"
                ));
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
    /// it was weighed with: the machine's latest OpenCode when termorcharness runs its version
    /// (`opencode::on_machine`, the rule of the app, with [`Self::compat`]).
    pub fn opencode_program(&self) -> (AcpConfig, ProgramChoice, Offline) {
        let compat = self.compat();
        let (config, program) =
            termorcharness::acp::opencode::on_machine(&self.data_dir(), &compat.manifest);
        (config, program, compat)
    }

    /// Flag `engine.sandbox`: the engine reads the task worktrees and `folder` (a
    /// task `--in-place`), writes only its account directory (added by the engine crate).
    pub fn engine_sandbox(&self, folder: Option<&Path>) -> Result<Option<EngineSandbox>, String> {
        termorcharness::engine::engine_sandbox(&self.data_dir(), &self.flags()?, folder)
            .map_err(|e| e.to_string())
    }

    pub fn claude_account(&self) -> Result<AccountId, String> {
        AccountId::parse_or_default(self.account.as_deref()).map_err(|e| e.to_string())
    }

    pub fn claude(&self) -> Result<ClaudeConfig, String> {
        let account = self.claude_account()?;
        let data_dir = self.data_dir();
        if self.claude_home.is_some() && self.account.is_some() {
            return Err("--claude-home et --account s’excluent".into());
        }
        let mut config = ClaudeConfig::for_account(&data_dir, &account);
        if let Some(home) = &self.claude_home {
            config.config_dir = home.clone();
        }
        // An account or a home the user named is never replaced by the CLI's login.
        if self.account.is_some() || self.claude_home.is_some() {
            config.cli_fallback = None;
        }
        config.model = self.claude_model.clone();
        config.effort = self.claude_effort.clone();
        config.refusal_fallback = self.claude_refusal_fallback;
        config.prompt_cache_ttl = self.claude_cache_ttl();
        config.sandbox = self.engine_sandbox(None)?;
        if self.claude_api_key_env.is_some() || self.claude_oauth_token_env.is_some() {
            config.secret_env = self.claude_secret_env()?;
        }
        Ok(config)
    }

    /// Reads the key of `--claude-api-key-env` once, before any thread, and removes its
    /// variable from this process: a kernel in a bench container inherits the harness's
    /// environment, and its cells must never read the key there.
    pub fn take_api_key(&mut self) -> Result<(), String> {
        let Some(name) = &self.claude_api_key_env else {
            return Ok(());
        };
        let value = std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .ok_or_else(|| format!("--claude-api-key-env : variable {name} absente ou vide"))?;
        std::env::remove_var(name);
        if value.trim().starts_with(OAUTH_TOKEN_PREFIX) {
            return Err(format!(
                "--claude-api-key-env : {name} contient un jeton OAuth, pas une clé d'API"
            ));
        }
        self.claude_api_key = Some(SecretValue::new(value));
        Ok(())
    }

    /// Reads the token of `--claude-oauth-token-env` once, before any thread, and removes
    /// its variable from this process, exactly as [`Options::take_api_key`] does.
    #[cfg(feature = "tbench")]
    pub fn take_oauth_token(&mut self) -> Result<(), String> {
        let Some(name) = &self.claude_oauth_token_env else {
            return Ok(());
        };
        let value = std::env::var(name)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
            .ok_or_else(|| {
                format!("--claude-oauth-token-env : variable {name} absente ou vide (claude setup-token)")
            })?;
        std::env::remove_var(name);
        if !value.starts_with(OAUTH_TOKEN_PREFIX) {
            return Err(format!(
                "--claude-oauth-token-env : {name} ne contient pas un jeton de claude setup-token ({OAUTH_TOKEN_PREFIX}…)"
            ));
        }
        self.claude_oauth_token = Some(SecretValue::new(value));
        Ok(())
    }

    /// Reads the ChatGPT access token and account id of `--codex-access-token-env` and
    /// `--codex-account-id-env` once, before any thread, and removes both variables from this
    /// process, as [`Options::take_api_key`] does. An expired token is refused here: nothing
    /// can renew it.
    #[cfg(feature = "tbench")]
    pub fn take_codex_login(&mut self) -> Result<(), String> {
        let (Some(token_name), Some(account_name)) =
            (&self.codex_access_token_env, &self.codex_account_id_env)
        else {
            return Ok(());
        };
        let take = |option: &str, name: &str| {
            let value = std::env::var(name)
                .ok()
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty());
            std::env::remove_var(name);
            value.ok_or_else(|| format!("{option} : variable {name} absente ou vide"))
        };
        let access_token = take("--codex-access-token-env", token_name);
        let account_id = take("--codex-account-id-env", account_name);
        let login = termorcharness::codex::auth::CliLogin {
            access_token: access_token?,
            account_id: account_id?,
        };
        if login.expires_within(Duration::ZERO) {
            return Err(format!(
                "--codex-access-token-env : {}",
                termorcharness::codex::auth::GIVEN_LOGIN_EXPIRED
            ));
        }
        self.codex_login = Some(login);
        Ok(())
    }

    /// The access token of `--codex-access-token-env`, to be masked in the task like a key.
    pub fn codex_secret(&self) -> Option<(String, SecretValue)> {
        #[cfg(feature = "tbench")]
        if let (Some(name), Some(login)) = (&self.codex_access_token_env, &self.codex_login) {
            return Some((name.clone(), SecretValue::new(login.access_token.clone())));
        }
        None
    }

    /// The key of `--claude-api-key-env`, kept in memory only: set last on Claude Code's
    /// cleaned environment as [`termorcharness::claude::API_KEY_ENV`] and masked in the
    /// task ([`crate::engines::mask_api_key`]). Never an OAuth token outside the bench
    /// binary: the engine crate of a default build refuses any other variable. In the
    /// bench binary, the token of `--claude-oauth-token-env` goes the same way as
    /// `termorcharness::claude::OAUTH_TOKEN_ENV`.
    pub fn claude_secret_env(&self) -> Result<SecretEnv, String> {
        #[cfg(feature = "tbench")]
        if self.claude_oauth_token_env.is_some() {
            let token = self
                .claude_oauth_token
                .clone()
                .ok_or("--claude-oauth-token-env : jeton non lu")?;
            return Ok(SecretEnv::new(vec![(
                termorcharness::claude::OAUTH_TOKEN_ENV.to_owned(),
                token,
            )]));
        }
        if self.claude_api_key_env.is_none() {
            return Ok(SecretEnv::default());
        }
        let key = self
            .claude_api_key
            .clone()
            .ok_or("--claude-api-key-env : clé non lue")?;
        Ok(SecretEnv::new(vec![(
            termorcharness::claude::API_KEY_ENV.to_owned(),
            key,
        )]))
    }

    /// Refuses the benchmark options this binary or this combination cannot honour,
    /// before anything starts.
    fn check_bench_options(&self) -> Result<(), String> {
        if self.workers && !cfg!(feature = "orchestration") {
            return Err("--workers : binaire compilé sans la fonctionnalité `orchestration` (ni travailleurs ni plans)".into());
        }
        if self.workers && self.in_place {
            return Err("--workers demande un worktree git, que --in-place n'a pas : un travailleur part d'une copie du dépôt".into());
        }
        if let Some(name) = &self.claude_api_key_env {
            if !cfg!(feature = "tbench") {
                return Err("--claude-api-key-env : binaire de banc seulement (compilé avec --features tbench)".into());
            }
            check_variable_name("--claude-api-key-env", name)?;
            if self.account.as_deref() == Some("cli") {
                return Err("--claude-api-key-env ne va pas avec --account cli : une clé d'API remplace le login".into());
            }
        }
        if let Some(name) = &self.claude_oauth_token_env {
            if !cfg!(feature = "tbench") {
                return Err("--claude-oauth-token-env : binaire de banc seulement (compilé avec --features tbench) ; termorcharness ne prend jamais de jeton Claude".into());
            }
            check_variable_name("--claude-oauth-token-env", name)?;
            if self.account.as_deref() == Some("cli") {
                return Err("--claude-oauth-token-env ne va pas avec --account cli : le jeton remplace le login".into());
            }
            if self.claude_api_key_env.is_some() {
                return Err("--claude-api-key-env et --claude-oauth-token-env s'excluent : une seule identité pour Claude Code".into());
            }
        }
        match (&self.codex_access_token_env, &self.codex_account_id_env) {
            (None, None) => {}
            (Some(token), Some(account)) => {
                if !cfg!(feature = "tbench") {
                    return Err("--codex-access-token-env : binaire de banc seulement (compilé avec --features tbench)".into());
                }
                check_variable_name("--codex-access-token-env", token)?;
                check_variable_name("--codex-account-id-env", account)?;
                if token == account {
                    return Err("--codex-access-token-env et --codex-account-id-env : deux variables distinctes".into());
                }
            }
            _ => return Err("--codex-access-token-env et --codex-account-id-env vont ensemble : le jeton et son compte ChatGPT".into()),
        }
        Ok(())
    }

    /// `--workers` serves the engines whose model acts through termorcharness's tools only.
    pub fn check_workers(&self, kinds: &[EngineKind]) -> Result<(), String> {
        let termorcharness = |k: &EngineKind| {
            matches!(
                k,
                EngineKind::Termorcharness | EngineKind::TermorcharnessClaude
            )
        };
        if self.workers && !kinds.iter().all(termorcharness) {
            return Err(
                "--workers ne sert qu'avec codex@termorcharness ou claude@termorcharness".into(),
            );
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
        if let Some(name) = &self.claude_api_key_env {
            options.insert("claudeApiKeyEnv".into(), name.clone().into());
        }
        if let Some(name) = &self.claude_oauth_token_env {
            options.insert("claudeOauthTokenEnv".into(), name.clone().into());
        }
        if let Some(name) = &self.codex_access_token_env {
            options.insert("codexAccessTokenEnv".into(), name.clone().into());
        }
        options
    }

    /// claude@termorcharness: 5-minute cache when no human answers (`--yes`): requests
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
            .map_or(Ok(EngineKind::Termorcharness), EngineKind::parse)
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
                .join("..")
                .join("apps")
                .join("inspector")
                .join("runs")
        })
    }

    pub fn cases_dir(&self) -> PathBuf {
        self.cases.clone().unwrap_or_else(bundled_cases_dir)
    }

    /// `--turn-timeout <s>`: the engine's own time from the prompt and from each tool
    /// result, as the host's `TURN_TIMEOUT` (`termorcharness-host/src/engines.rs`), whose 900 s
    /// it shares; no reason for that value is written here, it was already in the snapshot
    /// imported at the extraction (commit 9e2372e). Once spent, a turn whose model still
    /// writes goes on until `ACTIVITY_WINDOW` (300 s, `termorcharness-core/src/engine.rs`, no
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

    /// The CLI reads the app's word offline from `--data` alone: the cache restricts, and a
    /// local result counts when its digest is this build's adapter of the same engine.
    #[test]
    fn the_cli_weighs_programs_with_the_manifest_of_its_data_directory_only() {
        use termorcharness_core::compat::cache::{CacheFile, CACHE_FILE};
        use termorcharness_core::compat::validation::{platform, Validation, FILE};
        use termorcharness_core::compat::Status;
        let status = |options: &Options, engine: &str, version: &str| {
            options
                .compat()
                .manifest
                .resolve(engine, engine, Some(version))
                .status
        };
        let dir = tempfile::tempdir().unwrap();
        let cache = CacheFile {
            checked_at_ms: 1,
            manifest: Some(serde_json::json!({ "version": 2, "compatibility": [
                { "engine": "codex", "termorcharnessRange": ">=0.0.0",
                  "ranges": [{ "range": "=0.170.0", "status": "unsupported" }] }] })),
        };
        std::fs::write(
            dir.path().join(CACHE_FILE),
            serde_json::to_vec(&cache).unwrap(),
        )
        .unwrap();
        let validation = |engine: &str, version: &str, contract: String| Validation {
            engine: engine.into(),
            version: version.into(),
            contract,
            platform: platform(),
        };
        let opencode = || termorcharness::acp::opencode::CONTRACT.digest();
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
        assert!(given.compat().cached);
        assert_eq!(status(&given, "codex", "0.170.0"), Status::Unsupported);
        assert_eq!(status(&given, "opencode", "2.2.9"), Status::Supported);
        assert_eq!(status(&given, "codex", "0.171.0"), Status::Unknown);
        // Without `--data`: the embedded manifest alone, as before.
        let default = Options::default().compat();
        assert!(!default.cached && default.ignored.is_empty());
        assert_eq!(
            default.manifest,
            termorcharness_core::compat::Manifest::embedded()
        );
    }

    #[test]
    fn termorcharness_claude_caches_for_5_minutes_only_when_no_human_answers() {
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

    /// The default CLI never takes a key from its environment; the bench binary takes
    /// one by the variable's name, journaled without its value.
    #[test]
    fn an_api_key_variable_is_for_the_bench_binary_only() {
        let named = |name: &str| Options {
            claude_api_key_env: Some(name.into()),
            ..Options::default()
        };
        assert_eq!(
            named("ANTHROPIC_API_KEY").check_bench_options().is_ok(),
            cfg!(feature = "tbench")
        );
        assert!(named("anthropic key").check_bench_options().is_err());
        let cli = Options {
            account: Some("cli".into()),
            ..named("ANTHROPIC_API_KEY")
        };
        assert!(cli.check_bench_options().is_err());
        let mut options = named("TERMORCHARNESS_TEST_KEY_ABSENT_0");
        assert_eq!(
            options.run_options()["claudeApiKeyEnv"],
            "TERMORCHARNESS_TEST_KEY_ABSENT_0"
        );
        let error = options.take_api_key().unwrap_err();
        assert!(
            error.contains("TERMORCHARNESS_TEST_KEY_ABSENT_0"),
            "{error}"
        );
        assert!(options.claude_secret_env().is_err());
        std::env::set_var(
            "TERMORCHARNESS_TEST_KEY_SET_0",
            "sk-ant-test-0123456789abcdef",
        );
        let mut options = named("TERMORCHARNESS_TEST_KEY_SET_0");
        options.take_api_key().unwrap();
        // Gone from the environment a kernel would inherit, kept in memory only.
        assert!(std::env::var_os("TERMORCHARNESS_TEST_KEY_SET_0").is_none());
        let secret = options.claude_secret_env().unwrap();
        assert_eq!(secret.names(), ["ANTHROPIC_API_KEY"]);
        assert!(!format!("{secret:?} {:?}", options.claude_api_key).contains("sk-ant"));
        assert!(Options::default().claude_secret_env().unwrap().is_empty());
        // An OAuth token in the key's variable is refused, its value never shown.
        std::env::set_var("TERMORCHARNESS_TEST_KEY_SET_1", "sk-ant-oat01-FAKE");
        let error = named("TERMORCHARNESS_TEST_KEY_SET_1")
            .take_api_key()
            .unwrap_err();
        assert!(!error.contains("FAKE"), "{error}");
        assert!(std::env::var_os("TERMORCHARNESS_TEST_KEY_SET_1").is_none());
    }

    fn token_named(name: &str) -> Options {
        Options {
            claude_oauth_token_env: Some(name.into()),
            ..Options::default()
        }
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
        assert!(error.contains("qu'avec run"), "{error}");
        assert!(parse(&["run", "/repo", "--consigne-file"]).is_err());
    }

    /// The product rule holds in a build for the user: the option is refused before
    /// anything reads the variable, and no Claude Code token can come out of the options.
    #[cfg(not(feature = "tbench"))]
    #[test]
    fn the_default_cli_never_takes_an_oauth_token() {
        let error = token_named("CLAUDE_CODE_OAUTH_TOKEN")
            .check_bench_options()
            .unwrap_err();
        assert!(error.contains("binaire de banc seulement"), "{error}");
        std::env::set_var("TERMORCHARNESS_TEST_OAUTH_DEFAULT_0", "sk-ant-oat01-FAKE");
        let args = [
            "run",
            "--claude-oauth-token-env",
            "TERMORCHARNESS_TEST_OAUTH_DEFAULT_0",
        ];
        assert!(parse_from(args.iter().map(|a| a.to_string())).is_err());
        // Refused before it was read: the variable is still there, untouched.
        assert_eq!(
            std::env::var("TERMORCHARNESS_TEST_OAUTH_DEFAULT_0").as_deref(),
            Ok("sk-ant-oat01-FAKE")
        );
        std::env::remove_var("TERMORCHARNESS_TEST_OAUTH_DEFAULT_0");
        let options = token_named("TERMORCHARNESS_TEST_OAUTH_DEFAULT_0");
        assert!(options.claude_secret_env().unwrap().is_empty());
    }

    /// Bench binary: the token is read once, removed from the environment a kernel would
    /// inherit, handed to Claude Code under its own name; never with a key or the CLI's login.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_cli_takes_the_operators_oauth_token_once() {
        assert!(token_named("CLAUDE_CODE_OAUTH_TOKEN")
            .check_bench_options()
            .is_ok());
        assert!(token_named("oauth token").check_bench_options().is_err());
        let both = Options {
            claude_api_key_env: Some("ANTHROPIC_API_KEY".into()),
            ..token_named("CLAUDE_CODE_OAUTH_TOKEN")
        };
        assert!(both.check_bench_options().is_err());
        let cli = Options {
            account: Some("cli".into()),
            ..token_named("CLAUDE_CODE_OAUTH_TOKEN")
        };
        assert!(cli.check_bench_options().is_err());
        let mut options = token_named("TERMORCHARNESS_TEST_OAUTH_ABSENT_0");
        assert_eq!(
            options.run_options()["claudeOauthTokenEnv"],
            "TERMORCHARNESS_TEST_OAUTH_ABSENT_0"
        );
        assert!(options
            .take_oauth_token()
            .unwrap_err()
            .contains("TERMORCHARNESS_TEST_OAUTH_ABSENT_0"));
        assert!(options.claude_secret_env().is_err());
        // An API key in the token's variable: refused, removed, never shown.
        std::env::set_var("TERMORCHARNESS_TEST_OAUTH_SET_0", "sk-ant-api03-FAKE");
        let error = token_named("TERMORCHARNESS_TEST_OAUTH_SET_0")
            .take_oauth_token()
            .unwrap_err();
        assert!(!error.contains("FAKE"), "{error}");
        assert!(std::env::var_os("TERMORCHARNESS_TEST_OAUTH_SET_0").is_none());
        std::env::set_var("TERMORCHARNESS_TEST_OAUTH_SET_1", "sk-ant-oat01-FAKE");
        let args = [
            "run",
            "--claude-oauth-token-env",
            "TERMORCHARNESS_TEST_OAUTH_SET_1",
        ];
        let options = parse_from(args.iter().map(|a| a.to_string())).unwrap();
        assert!(std::env::var_os("TERMORCHARNESS_TEST_OAUTH_SET_1").is_none());
        let secret = options.claude_secret_env().unwrap();
        assert_eq!(secret.names(), ["CLAUDE_CODE_OAUTH_TOKEN"]);
        assert!(!format!("{secret:?} {:?}", options.claude_oauth_token).contains("FAKE"));
    }

    fn codex_login_named(token: &str, account: &str) -> Vec<String> {
        [
            "run",
            "--codex-access-token-env",
            token,
            "--codex-account-id-env",
            account,
        ]
        .iter()
        .map(|a| a.to_string())
        .collect()
    }

    /// The default CLI never takes a ChatGPT token from its environment: refused before
    /// anything reads the variables.
    #[cfg(not(feature = "tbench"))]
    #[test]
    fn the_default_cli_never_takes_a_codex_access_token() {
        std::env::set_var("TERMORCHARNESS_TEST_CODEX_DEFAULT_0", "eyJ.e30.x");
        let args = codex_login_named(
            "TERMORCHARNESS_TEST_CODEX_DEFAULT_0",
            "TERMORCHARNESS_TEST_CODEX_DEFAULT_1",
        );
        let Err(error) = parse_from(args.into_iter()) else {
            panic!("--codex-access-token-env accepted outside the bench binary");
        };
        assert!(error.contains("binaire de banc seulement"), "{error}");
        assert!(std::env::var_os("TERMORCHARNESS_TEST_CODEX_DEFAULT_0").is_some());
        std::env::remove_var("TERMORCHARNESS_TEST_CODEX_DEFAULT_0");
        assert!(Options::default().codex_secret().is_none());
    }

    /// Bench binary: the token and its account are read once, removed from the environment a
    /// kernel would inherit, given to Codex as a borrowed login and masked in the task.
    #[cfg(feature = "tbench")]
    #[test]
    fn the_bench_cli_takes_a_codex_access_token_once() {
        let parse = |args: Vec<String>| parse_from(args.into_iter());
        let one = Options {
            codex_access_token_env: Some("TOKEN".into()),
            ..Options::default()
        };
        assert!(one.check_bench_options().is_err());
        assert!(parse(codex_login_named("token", "ACCOUNT")).is_err());
        let token = "eyJhbGciOiJub25lIn0.eyJleHAiOjk5OTk5OTk5OTl9.FAKE";
        std::env::set_var("TERMORCHARNESS_TEST_CODEX_SET_0", token);
        std::env::set_var("TERMORCHARNESS_TEST_CODEX_SET_1", "acct-fake");
        let options = parse(codex_login_named(
            "TERMORCHARNESS_TEST_CODEX_SET_0",
            "TERMORCHARNESS_TEST_CODEX_SET_1",
        ))
        .unwrap();
        assert!(std::env::var_os("TERMORCHARNESS_TEST_CODEX_SET_0").is_none());
        assert!(std::env::var_os("TERMORCHARNESS_TEST_CODEX_SET_1").is_none());
        assert_eq!(
            options.run_options()["codexAccessTokenEnv"],
            "TERMORCHARNESS_TEST_CODEX_SET_0"
        );
        let (source, secret) = options.codex_secret().unwrap();
        assert_eq!(source, "TERMORCHARNESS_TEST_CODEX_SET_0");
        assert_eq!(secret.expose(), token);
        assert!(!format!("{secret:?} {:?}", options.codex_login).contains("FAKE"));
        let login = options.codex_login.clone().unwrap();
        assert_eq!(login.account_id, "acct-fake");
        // An expired token: refused with its reason, removed, never shown.
        std::env::set_var(
            "TERMORCHARNESS_TEST_CODEX_SET_2",
            "eyJhbGciOiJub25lIn0.eyJleHAiOjF9.FAKE",
        );
        std::env::set_var("TERMORCHARNESS_TEST_CODEX_SET_3", "acct-fake");
        let Err(error) = parse(codex_login_named(
            "TERMORCHARNESS_TEST_CODEX_SET_2",
            "TERMORCHARNESS_TEST_CODEX_SET_3",
        )) else {
            panic!("expired token accepted");
        };
        assert!(error.contains("jeton d'accès ChatGPT expiré"), "{error}");
        assert!(!error.contains("FAKE"), "{error}");
        assert!(std::env::var_os("TERMORCHARNESS_TEST_CODEX_SET_2").is_none());
        assert!(std::env::var_os("TERMORCHARNESS_TEST_CODEX_SET_3").is_none());
    }
}
