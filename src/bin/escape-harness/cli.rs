//! Command-line options and what they resolve to (data directory, engine
//! configurations, windows, sockets).
use crate::engines::{EngineKind, ALL_ENGINES};
use escape_harness::analysis;
use escape_harness::claude::accounts::AccountId;
use escape_harness::claude::{CacheTtl, ClaudeConfig};
use escape_harness::codex::{CodexConfig, EngineSandbox};
use escape_harness::flags::{self, Flags};
use escape_harness::harness::Budget;
use escape_harness::kernel::Cap;
use escape_harness::mcp::ServerSpec;
use escape_harness::permissions::Scope;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Default)]
pub struct Options {
    pub yes: bool,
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
    pub request_review: bool,
    pub mcp: Vec<ServerSpec>,
    pub since: Option<String>,
    pub task: Option<String>,
    pub json: bool,
    pub socket: Option<PathBuf>,
    pub after: Option<i64>,
    pub positional: Vec<String>,
}

pub fn parse() -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = |name: &str| {
            args.next()
                .ok_or_else(|| format!("{name} attend une valeur"))
        };
        match arg.as_str() {
            "--yes" => options.yes = true,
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
            "--request-review" => options.request_review = true,
            "--mcp" => {
                let spec = ServerSpec::parse(&value("--mcp")?)?;
                if options.mcp.iter().any(|s| s.name == spec.name) {
                    return Err(format!("--mcp : serveur {} donné deux fois", spec.name));
                }
                options.mcp.push(spec);
            }
            "--since" => options.since = Some(value("--since")?),
            "--task" => options.task = Some(value("--task")?),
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
    if options.grant.is_some() && !options.yes {
        return Err("--grant ne sert qu'avec --yes (sinon, répondre t ou T à la carte)".into());
    }
    Ok(options)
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
            .unwrap_or_else(escape_platform::default_data_dir)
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
            .unwrap_or_else(|| escape_api::socket_path(&self.data_dir()))
    }

    pub fn codex(&self) -> Result<CodexConfig, String> {
        let mut config = CodexConfig::isolated(&self.data_dir());
        if let Some(home) = &self.codex_home {
            config.codex_home = home.clone();
            // An existing home keeps its own credential store unless told otherwise.
            config.credentials_store = None;
        }
        if let Some(store) = &self.credentials {
            if !["keyring", "file", "auto"].contains(&store.as_str()) {
                return Err(format!(
                    "--credentials : keyring, file ou auto, pas {store}"
                ));
            }
            config.credentials_store = Some(store.clone());
        }
        config.model = self.model.clone();
        config.reasoning_effort = self.effort.clone();
        config.sandbox = self.engine_sandbox(None)?;
        Ok(config)
    }

    /// Flag `engine.sandbox`: the engine reads the task worktrees and `folder` (a
    /// task `--in-place`), writes only its account directory (added by the engine crate).
    pub fn engine_sandbox(&self, folder: Option<&Path>) -> Result<Option<EngineSandbox>, String> {
        escape_harness::engine::engine_sandbox(&self.data_dir(), &self.flags()?, folder)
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
        config.model = self.claude_model.clone();
        config.effort = self.claude_effort.clone();
        config.refusal_fallback = self.claude_refusal_fallback;
        config.prompt_cache_ttl = self.claude_cache_ttl();
        config.sandbox = self.engine_sandbox(None)?;
        Ok(config)
    }

    /// claude@escape: 5-minute cache when no human answers (`--yes`): requests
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
            .map_or(Ok(EngineKind::Escape), EngineKind::parse)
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
        self.cases
            .clone()
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("usecases"))
    }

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

    #[test]
    fn escape_claude_caches_for_5_minutes_only_when_no_human_answers() {
        let mut options = Options::default();
        assert_eq!(options.claude_cache_ttl(), None);
        options.yes = true;
        assert_eq!(options.claude_cache_ttl(), Some(CacheTtl::FiveMinutes));
        options.claude_cache_ttl = Some(CacheTtl::OneHour);
        assert_eq!(options.claude_cache_ttl(), Some(CacheTtl::OneHour));
    }
}
