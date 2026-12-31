//! The `orcharness-bash` command: parses the options of `run`, takes the credential and the
//! secrets out of the environment by re-executing itself with them on a pipe, starts the
//! egress proxy and the sandbox, then hands the task to the chosen backend (`claude` or `api`).
//! The `sandbox-init` entry is the same binary running inside the sandbox (bubblewrap
//! on Linux, Seatbelt on macOS). `--data <dir>` serves the local RPC (`daemon.rs`), which
//! `attach --data <dir>` reaches, and starts when needed, for a client that comes over SSH.
//! What differs between operating systems is in `os.rs`.
#![deny(missing_docs)]

mod acp;
mod acp_agents;
mod agent;
#[cfg(feature = "api")]
mod api;
mod attachments;
#[path = "../../shared/audit.rs"]
#[allow(dead_code)] // orcli alone checks an export.
mod audit;
mod bash;
mod changes;
mod claude;
#[path = "../../shared/claude_title.rs"]
mod claude_title;
mod context;
#[path = "../../shared/native_import.rs"]
mod conversation;
mod copies;
mod daemon;
mod docker;
mod engines;
#[path = "../../shared/folder_file.rs"]
#[allow(dead_code)] // The Kernel alone removes folders and sweeps what a stop left.
mod folder_file;
#[path = "../../shared/folder_watch.rs"]
mod folder_watch;
mod folders;
mod guards;
mod import;
mod mcp;
mod media;
mod memory;
mod meter;
mod native;
mod opencode;
mod org;
#[path = "../../shared/org_policy.rs"]
#[allow(dead_code)] // The Kernel alone starts the MCP servers.
mod org_policy;
mod os;
mod proxy;
mod refusal;
mod rewrite;
#[path = "../../shared/root_ledger.rs"]
mod root_ledger;
mod rules;
mod sandbox;
#[cfg(target_os = "macos")]
mod seatbelt;
#[path = "../../shared/secret_names.rs"]
mod secret_names;
#[path = "../../shared/skill_arguments.rs"]
mod skill_arguments;
mod skills;
#[path = "../../shared/sound.rs"]
mod sound;
mod tools;
#[path = "../../shared/write_preview.rs"]
mod write_preview;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "usage: orcharness-bash run (--task <text> | --task-file <file>) --workdir <dir> [options]
       orcharness-bash login <claude|codex|grok|opencode> [device]
       orcharness-bash --data <dir> [--stdio]
       orcharness-bash attach --data <dir>
       orcharness-bash --version

options:
  --backend <claude|codex|grok|opencode|api>  claude (default): the `claude -p` CLI ($ORCHARNESS_BASH_CLAUDE, else `claude` in
                          the PATH) on the host's Claude login, or the token in CLAUDE_CODE_OAUTH_TOKEN;
                          codex and grok: the installed CLI's OAuth login, with Bash in the platform sandbox;
                          opencode: `opencode run` ($ORCHARNESS_BASH_OPENCODE, else the PATH) on its own login,
                          --model provider/model, --effort as its variant, Bash in the platform sandbox;
                          api: direct Messages API calls with ANTHROPIC_API_KEY (feature `api`)
  --max-turns <n>         turn limit: requests to the model (default: no limit, as orcharness-kernel)
  --max-tool-calls <n>    bash calls run at most; the next one is not run and the run stops
                          (default: no limit)
  --model <id>            model for the selected backend (default Claude model: claude-opus-5-5)
  --max-tokens <n>        max output tokens per request (api default 8192, claude: Claude Code's)
  --temperature <f>       sampling temperature (api only; default: API default)
  --no-meter               do not add the meter line (turn, context, tokens, known cost, elapsed time) to
                          the first tool result of each request (ablation; on by default)
  --cache-history          keep recent cache breakpoints (direct API only)
  --editable-context       let bash edit prior exchanges (direct API and bwrap)
  --no-keep-outputs        do not keep a copy of cut bash output (kept by default: bwrap, Docker or api + none)
  --no-background          kill a command at its delay instead of moving it to the background (ablation)
  --no-view-media          offer only the bash tool, not view_media (ablation; Grok and OpenCode never
                          get view_media: their transport carries no image)
  --trace                  journal the sanitized API request changes or SDK tool results
  --no-python-rule         omit the Python large-integer rule from the system prompt
  --no-cache              disable prompt caching
  --cache-ttl <5m|1h>     prompt cache lifetime (default 5m; list price on a subscription: 5m writes $5/M, 1h writes $8/M)
  --effort <level>        reasoning effort for Claude, Codex or Grok (values depend on the engine)
  --fast <tier>           Claude and Codex: the model's fast tier (Claude: `fast`; Codex: its service tier)
  --account-home <dir>    Claude: CLAUDE_CONFIG_DIR of another login than Claude Code's own
  --max-output-bytes <n>  bash output kept per call, head + tail (default 16000, max 2097152)
  --code-mode             experimental: select results with QuickJS and await sandboxed Bash commands
  --timeout <s>           default and upper bound of `async_after` in seconds (default 120)
  --max-timeout <s>       lifetime of a background command; with --no-background, upper bound for
                          `async_after` (default 600)
  --subagents             let Claude Code or Codex start its own sub-agents, with bash as their only way to act
  --delegate              let the model start sub-agents on the engines of this machine, whatever its own, with
                          bash in the same sandbox: those installed and signed in, ACP agents included
  --agent <id>            the ACP agent of --backend acp: one that is installed, or declared in
                          ~/.config/orcharness/acp-agents.json
  --web-search            let it search the web through its provider (nothing connects from here)
  --user-rules            also give the model the user's own instructions, those the engine's CLI reads by
                          itself, and for Claude the project's CLAUDE.md (off: AGENTS.md of the workdir only)
  --unattended            nobody answers the cards (orcli -p): Docker is refused at once, even when Claude
                          Code's auto mode would allow the command
  --attended              a person answers the cards: in Auto, Claude Code's auto mode judges the commands,
                          Docker's included (without it: Docker asks on a card)
  --skills-dir <dir>      skills directory (default <workdir>/skills)
  --audit <dir>           where the audit log goes, outside the workdir: needed when the organization's rules
                          (docs/agents/org-policy.md) ask for one, unused otherwise
  --journal <file>        new JSONL journal, outside the workdir (default ./orcharness-bash-<unix time>-<pid>.jsonl,
                          or in the temp dir when . is inside the workdir)
  --base-url <url>        api only: base URL (default $ANTHROPIC_BASE_URL, else https://api.anthropic.com)
  --sandbox <kind>        where bash runs: bwrap (default on Linux: namespaces, read-only system dirs,
                          workdir the only writable host path, network only through the egress proxy);
                          seatbelt (default on macOS: sandbox-exec, the same confinement as far as
                          Seatbelt allows; see README);
                          none (api only: on the host, same proxy, no isolation);
                          docker:[<user>@]<container> (each command through `docker exec` in that
                          running container, as <user> if given, --workdir being a path in the
                          container; no proxy, no secret)
  --secret <NAME=h1,h2>   the value is read from $NAME; bash only sees NAME=LEAN_SECRET_NAME and the
                          proxy swaps it for the value in credential headers of http:// requests to
                          h1, h2 (sent over HTTPS)
  --allow-host <h1,h2>    hosts reachable through the proxy without secrets (HTTPS tunnels allowed)
  --npm-registry          allow CONNECT only to the public npm registry on port 443
  --session-id <uuid>     create a persistent session for Claude, Codex or Grok
  --resume <uuid>         continue that session in this new process (excludes --session-id)
  --import <file>         claude and codex: the new session goes on from this copy of a conversation
  --stop-file <path>      the Stop: once the file exists, the running command is killed (bwrap or Docker), the
                          turn interrupted, a `stop` line journaled and the file removed
  --then <text>           claude only: a second user message, sent once the first turn has ended
  --refusal-fallback      claude only: when the model refuses, Claude Code retries on another model and
                          keeps it; a refusal no model takes over starts a new session that continues
                          the task, twice at most (default off: a refusal ends the run as `refusal`)

The credential (ANTHROPIC_API_KEY for api, the optional CLAUDE_CODE_OAUTH_TOKEN
for claude) and the secrets are read from their variables; the harness then
re-executes itself without them, nor the other credential variable, in its
environment (values go through a pipe). The model is called from the host
(claude gets the token in its environment only); the bwrap sandbox and the
docker container never get a credential nor a secret value, and bash never
reads ~/.claude (empty $HOME in bwrap). With --sandbox none, bash runs as the
same user and can read the environment of the process that launched the
harness: do not export secrets there in that mode.";

const KEY_VAR: &str = "ANTHROPIC_API_KEY";
/// Credential variables, both removed from the re-executed harness.
const CREDENTIALS: [&str; 2] = [KEY_VAR, claude::TOKEN_VAR];
const KEY_ON_STDIN: &str = "ORCHARNESS_BASH_KEY_ON_STDIN";

/// Take the credential (`cred`, empty when absent and not `required`) and the
/// secret values out of this process's environment: the first call
/// re-executes the binary with them on a stdin pipe (a JSON array:
/// credential first, then one value per name); the second reads them.
fn read_secrets(cred: &str, required: bool, names: &[String]) -> Result<Vec<String>, String> {
    if std::env::var_os(KEY_ON_STDIN).is_some() {
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| format!("reading the secrets pipe: {e}"))?;
        return serde_json::from_str(&text).map_err(|e| format!("secrets pipe: {e}"));
    }
    let all: Vec<&str> = std::iter::once(cred)
        .chain(names.iter().map(String::as_str))
        .collect();
    let mut values = Vec::new();
    for name in &all {
        let value = std::env::var(name).ok().filter(|v| !v.is_empty());
        let value = match value {
            Some(v) => v,
            None if *name == cred && !required => String::new(),
            None => return Err(format!("{name} is not set")),
        };
        // The proxy cannot tell a shorter value echoed back from ordinary text.
        if *name != cred && value.len() < proxy::MIN_SECRET_LEN {
            let min = proxy::MIN_SECRET_LEN;
            return Err(format!("{name} is shorter than {min} bytes"));
        }
        values.push(value);
    }
    // A relay process reads the whole array, then writes it to the pipe the
    // re-executed harness reads: no write waits on a reader that has not
    // started yet, whatever the pipe capacity.
    let (reader, writer) = std::io::pipe().map_err(|e| format!("pipe: {e}"))?;
    let exe = os::self_exe().map_err(|e| format!("this executable: {e}"))?;
    let mut relay = Command::new(&exe)
        .arg("secrets-relay")
        .env_clear()
        .stdin(Stdio::piped())
        .stdout(writer)
        .spawn()
        .map_err(|e| format!("secrets relay: {e}"))?;
    let json = serde_json::to_string(&values).unwrap_or_default();
    relay
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(json.as_bytes())
        .map_err(|e| format!("secrets relay: {e}"))?;
    let mut args = std::env::args_os();
    let mut cmd = Command::new(&exe);
    let arg0 = args.next().unwrap_or_default();
    cmd.args(args);
    for name in all.into_iter().chain(CREDENTIALS) {
        cmd.env_remove(name);
    }
    let err = os::exec(cmd.env(KEY_ON_STDIN, "1").stdin(reader), arg0);
    Err(format!("re-exec without the secrets failed: {err}"))
}

/// `NAME=host1,host2`: a variable name the sandbox does not already use.
fn parse_secret(spec: &str) -> Result<(String, Vec<String>), String> {
    let (name, hosts) = spec
        .split_once('=')
        .ok_or("--secret: expected NAME=host[,host]")?;
    let valid = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let reserved = CREDENTIALS.contains(&name)
        || bash::ENV_ALLOWLIST.contains(&name)
        || name.to_ascii_lowercase().ends_with("_proxy");
    if !valid || reserved {
        return Err(format!("--secret: invalid or reserved name {name}"));
    }
    Ok((name.to_string(), hosts_list(hosts, "--secret")?))
}

fn hosts_list(list: &str, flag: &str) -> Result<Vec<String>, String> {
    let hosts: Vec<String> = list
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();
    if hosts
        .iter()
        .any(|h| h.is_empty() || h.contains(['/', ':', '@']))
    {
        return Err(format!("{flag}: expected host names, got {list}"));
    }
    Ok(hosts)
}

/// Whether bwrap, mounting `dir`, would show the Claude login. Canonical paths
/// (a symlink is mounted as its target); `secrets`: ~/.claude, then its
/// credentials files. A workdir or skills dir (`user`) is mounted over the
/// empty $HOME: one that is $HOME, holds it, lies in ~/.claude or holds the
/// login exposes it. A system dir is mounted under the empty tmpfs of
/// `tmpfs_home` (the $HOME as bwrap gets it): it exposes a credential that
/// lies in it outside that tmpfs.
fn exposes(dir: &Path, user: bool, home: &Path, tmpfs_home: &Path, secrets: &[PathBuf]) -> bool {
    if user {
        home.starts_with(dir)
            || dir.starts_with(&secrets[0])
            || secrets.iter().any(|s| s.starts_with(dir))
    } else {
        // As `Sandbox::spawn` mounts it: an absolute $HOME only, never over `/`.
        let masked = |s: &PathBuf| {
            tmpfs_home.is_absolute() && tmpfs_home != Path::new("/") && s.starts_with(tmpfs_home)
        };
        secrets.iter().any(|s| s.starts_with(dir) && !masked(s))
    }
}

/// `path` where it will be: its longest existing ancestor with its links resolved, then the
/// names that do not exist yet. A link that leads nowhere, or a `..` among those names, is an
/// error: what it would make is not known.
fn resolved(path: &Path) -> Result<PathBuf, String> {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if at.symlink_metadata().is_ok() {
            let real = at
                .canonicalize()
                .map_err(|_| format!("{} leads nowhere", at.display()))?;
            return Ok(rest.iter().rev().fold(real, |path, name| path.join(name)));
        }
        let name = at.file_name().ok_or("no folder of it exists")?;
        rest.push(name.to_owned());
        at = at
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
    }
}

/// Config, base URL (api backend), secret specs.
type Parsed = (agent::Config, String, Vec<(String, Vec<String>)>);

fn parse(args: &[String]) -> Result<Parsed, String> {
    if args.first().map(String::as_str) != Some("run") {
        return Err("expected the `run` subcommand".into());
    }
    let mut selected_model = None;
    let (mut delegate, mut acp_agent) = (false, None);
    let mut cfg = agent::Config {
        task: String::new(),
        workdir: PathBuf::new(),
        skills_dir: PathBuf::new(),
        journal: PathBuf::new(),
        backend: agent::BackendKind::Claude,
        agent: None,
        model: "claude-opus-5-5".into(),
        max_turns: agent::NO_LIMIT,
        max_tool_calls: None,
        max_tokens: None,
        temperature: None,
        cache: true,
        cache_ttl: "5m".into(),
        effort: None,
        fast: None,
        account_home: None,
        max_output_bytes: 16_000,
        default_timeout: 120,
        max_timeout: 600,
        max_async_after: 0,
        sandbox: sandbox::Backend::native(),
        read_only: false,
        approval_socket: None,
        taken_ports: None,
        mcp_socket: None,
        hook_socket: None,
        mcp_servers: Vec::new(),
        notes: false,
        folders: Vec::new(),
        control_socket: None,
        admitted: false,
        copies: None,
        sounds: Vec::new(),
        project: None,
        created: None,
        package_cache: None,
        user_rules: false,
        unattended: false,
        attended: false,
        policy: Arc::default(),
        connection: org_policy::Connection::Account,
        org: Arc::default(),
        session: None,
        resume: false,
        import: None,
        stop_file: None,
        then: None,
        refusal_fallback: false,
        meter: true,
        cache_history: false,
        editable_context: false,
        keep_outputs: true,
        code_mode: false,
        background: true,
        view_media: true,
        subagents: false,
        delegates: Vec::new(),
        web_search: false,
        trace: false,
        python_rule: true,
    };
    let (mut secrets, mut allow_hosts) = (Vec::new(), Vec::new());
    let mut npm_registry = false;
    let mut base_url = None;
    let mut skills_dir = None;
    let mut journal = None;
    let (mut audit, mut known, mut whose) = (None, None, None);
    let mut it = args[1..].iter();
    while let Some(flag) = it.next() {
        match flag.as_str() {
            "--npm-registry" => {
                npm_registry = true;
                continue;
            }
            "--code-mode" => {
                cfg.code_mode = true;
                continue;
            }
            "--editable-context" => {
                cfg.editable_context = true;
                continue;
            }
            "--no-keep-outputs" => {
                cfg.keep_outputs = false;
                continue;
            }
            "--no-background" => {
                cfg.background = false;
                continue;
            }
            "--no-view-media" => {
                cfg.view_media = false;
                continue;
            }
            "--subagents" => {
                cfg.subagents = true;
                continue;
            }
            "--admitted" => {
                cfg.admitted = true;
                continue;
            }
            "--delegate" => {
                delegate = true;
                continue;
            }
            "--web-search" => {
                cfg.web_search = true;
                continue;
            }
            "--read-only-project" => {
                cfg.read_only = true;
                continue;
            }
            "--user-rules" => {
                cfg.user_rules = true;
                continue;
            }
            "--unattended" => {
                cfg.unattended = true;
                continue;
            }
            "--notes" => {
                cfg.notes = true;
                continue;
            }
            "--attended" => {
                cfg.attended = true;
                continue;
            }
            // `--meter` is the default, still accepted.
            "--meter" | "--no-meter" => {
                cfg.meter = flag == "--meter";
                continue;
            }
            "--cache-history" => {
                cfg.cache_history = true;
                continue;
            }
            "--trace" => {
                cfg.trace = true;
                continue;
            }
            "--no-python-rule" => {
                cfg.python_rule = false;
                continue;
            }
            _ => {}
        }
        if flag == "--no-cache" {
            cfg.cache = false;
            continue;
        }
        if flag == "--refusal-fallback" {
            cfg.refusal_fallback = true;
            continue;
        }
        let value = it.next().ok_or(format!("missing value for {flag}"))?;
        let num = |v: &str| {
            v.parse::<u64>()
                .map_err(|_| format!("{flag}: not a number"))
        };
        match flag.as_str() {
            "--task" => cfg.task = value.clone(),
            // Keeps the task out of the process list: a model's `pkill -f <word of the task>`
            // would otherwise kill the harness.
            // A regular file only: the re-exec reads `parse` again with the key on its
            // stdin, so /dev/stdin, a pipe or a device would hand it the key as the task.
            "--task-file" => {
                let meta =
                    std::fs::metadata(value).map_err(|e| format!("--task-file {value}: {e}"))?;
                if !meta.is_file() {
                    return Err(format!("--task-file {value}: not a regular file"));
                }
                cfg.task = std::fs::read_to_string(value)
                    .map_err(|e| format!("--task-file {value}: {e}"))?
            }
            "--workdir" => cfg.workdir = PathBuf::from(value),
            "--max-turns" => cfg.max_turns = num(value)? as u32,
            "--max-tool-calls" => cfg.max_tool_calls = Some(num(value)? as u32),
            "--model" => selected_model = Some(value.clone()),
            "--max-tokens" => cfg.max_tokens = Some(num(value)? as u32),
            "--cache-ttl" if ["5m", "1h"].contains(&value.as_str()) => {
                cfg.cache_ttl = value.clone()
            }
            "--cache-ttl" => return Err("--cache-ttl: expected 5m or 1h".into()),
            "--effort" if !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase()) => {
                cfg.effort = Some(value.clone())
            }
            "--effort" => return Err("--effort: expected a level such as low, high or max".into()),
            "--fast" if !value.is_empty() => cfg.fast = Some(value.clone()),
            "--fast" => return Err("--fast: expected the name of a tier".into()),
            "--agent" => acp_agent = Some(value.clone()),
            "--account-home" => cfg.account_home = Some(PathBuf::from(value)),
            "--backend" => {
                cfg.backend = match value.as_str() {
                    "claude" => agent::BackendKind::Claude,
                    "codex" => agent::BackendKind::Codex,
                    "grok" => agent::BackendKind::Grok,
                    "opencode" => agent::BackendKind::OpenCode,
                    "acp" => agent::BackendKind::Acp,
                    "api" if cfg!(feature = "api") => agent::BackendKind::Api,
                    "api" => return Err("--backend api: built without the `api` feature".into()),
                    _ => {
                        return Err(
                            "--backend: expected claude, codex, grok, opencode, acp or api".into(),
                        );
                    }
                }
            }
            "--temperature" => {
                cfg.temperature = Some(value.parse().map_err(|_| "--temperature: not a number")?)
            }
            "--max-output-bytes" => cfg.max_output_bytes = num(value)? as usize,
            "--timeout" => cfg.default_timeout = num(value)?,
            "--max-timeout" => cfg.max_timeout = num(value)?,
            "--skills-dir" => skills_dir = Some(PathBuf::from(value)),
            "--journal" => journal = Some(PathBuf::from(value)),
            "--audit" => audit = Some(PathBuf::from(value)),
            // The daemon's: the rules it checked, and whose turn this is.
            "--policy" => known = Some(value.clone()),
            "--audited" => {
                whose = Some(org::Whose::parse(value).ok_or("--audited: not a turn")?);
            }
            "--base-url" => base_url = Some(value.clone()),
            "--sandbox" => {
                cfg.sandbox = match value.as_str() {
                    "bwrap" => sandbox::Backend::Bwrap,
                    "seatbelt" if cfg!(target_os = "macos") => sandbox::Backend::Seatbelt,
                    "seatbelt" => return Err("--sandbox seatbelt: macOS only".into()),
                    "none" => sandbox::Backend::None,
                    v => {
                        // Each part an option-free word: `docker exec` gets them as arguments.
                        let word = |s: &str| {
                            !s.is_empty()
                                && !s.starts_with('-')
                                && s.chars()
                                    .all(|c| c.is_ascii_alphanumeric() || "_.:-".contains(c))
                        };
                        match v.strip_prefix("docker:") {
                            Some(spec)
                                if spec.split('@').count() <= 2 && spec.split('@').all(word) =>
                            {
                                sandbox::Backend::Docker(spec.into())
                            }
                            _ => {
                                return Err("--sandbox: expected bwrap, seatbelt, none or \
                                            docker:[<user>@]<container>"
                                    .into());
                            }
                        }
                    }
                }
            }
            "--secret" => {
                let (name, hosts) = parse_secret(value)?;
                // One token must never contain another (LEAN_SECRET_A, LEAN_SECRET_A_B).
                if let Some((n, _)) = secrets
                    .iter()
                    .find(|(n, _): &&(String, _)| n.starts_with(&name) || name.starts_with(n))
                {
                    return Err(format!("--secret {name} clashes with {n}"));
                }
                secrets.push((name, hosts));
            }
            "--allow-host" => allow_hosts.extend(hosts_list(value, flag)?),
            "--session-id" | "--resume" if cfg.session.is_some() => {
                return Err("--session-id and --resume exclude each other".into());
            }
            // A UUID, as Claude Code requires: never an option nor a path.
            "--session-id" | "--resume"
                if value.len() == 36
                    && value.chars().all(|c| c.is_ascii_hexdigit() || c == '-') =>
            {
                cfg.session = Some(value.clone());
                cfg.resume = flag == "--resume";
            }
            "--session-id" | "--resume" => return Err(format!("{flag}: expected a UUID")),
            "--import" => cfg.import = Some(PathBuf::from(value)),
            "--stop-file" => cfg.stop_file = Some(PathBuf::from(value)),
            "--approval-socket" => cfg.approval_socket = Some(PathBuf::from(value)),
            "--taken-ports" => cfg.taken_ports = Some(sandbox::ports(value)?),
            "--mcp-socket" => cfg.mcp_socket = Some(PathBuf::from(value)),
            "--hook-socket" => cfg.hook_socket = Some(PathBuf::from(value)),
            "--control-socket" => cfg.control_socket = Some(PathBuf::from(value)),
            "--sound" => {
                let (sha256, path) = value
                    .split_once(':')
                    .ok_or("--sound: expected <sha256>:<path>")?;
                cfg.sounds.push((sha256.to_owned(), PathBuf::from(path)));
            }
            "--copies" => cfg.copies = Some(PathBuf::from(value)),
            "--created" => cfg.created = Some(PathBuf::from(value)),
            "--cache" => cfg.package_cache = Some(PathBuf::from(value)),
            "--folder" => cfg.folders.push(PathBuf::from(value)),
            "--mcp-servers" => {
                cfg.mcp_servers = value.split(',').map(str::to_owned).collect();
            }
            "--then" => cfg.then = Some(value.clone()),
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if cfg.task.is_empty() || cfg.workdir.as_os_str().is_empty() {
        return Err("--task (or --task-file) and --workdir are required".into());
    }
    let native_bash = matches!(
        cfg.backend,
        agent::BackendKind::Codex
            | agent::BackendKind::Grok
            | agent::BackendKind::OpenCode
            | agent::BackendKind::Acp
    );
    if let Some(model) = selected_model {
        cfg.model = model;
    } else if native_bash {
        cfg.model.clear();
    }
    if native_bash {
        if !cfg.sandbox.isolated() {
            return Err(
                "Codex, Grok, OpenCode and ACP agents require the bwrap or seatbelt sandbox".into(),
            );
        }
        // Codex's dynamic tools return images; Grok's answer schema, OpenCode's MCP relay and
        // the one of ACP agents carry none.
        if cfg.backend != agent::BackendKind::Codex {
            cfg.view_media = false;
        }
    }
    let native = matches!(
        cfg.backend,
        agent::BackendKind::Codex | agent::BackendKind::Claude
    );
    if delegate && !((native || native_bash) && cfg.sandbox.isolated()) {
        return Err("--delegate needs the bwrap or seatbelt sandbox, and not --backend api".into());
    }
    if (cfg.subagents || cfg.web_search) && !(native && cfg.sandbox.isolated()) {
        return Err(
            "--subagents and --web-search need --backend claude or codex in the bwrap or seatbelt sandbox"
                .into(),
        );
    }
    // A child's requests and calls are its own: a cap of the run would not hold them.
    if (cfg.subagents || delegate)
        && (cfg.max_turns != agent::NO_LIMIT || cfg.max_tool_calls.is_some())
    {
        return Err("--subagents and --delegate have no --max-turns nor --max-tool-calls".into());
    }
    if (cfg.backend == agent::BackendKind::Acp) != acp_agent.is_some() {
        return Err("--agent names the agent of --backend acp, and goes with it alone".into());
    }
    if let Some(id) = acp_agent {
        let (agents, problems) = engines::agents();
        let agent = agents.into_iter().find(|engine| engine.id == id);
        cfg.agent = Some(agent.and_then(|engine| engine.agent).ok_or_else(|| {
            let why = problems
                .iter()
                .find(|why| why.starts_with(&format!("{id}:")));
            let why = why.map(|why| format!(" ({why})")).unwrap_or_default();
            format!("--agent {id}: no such ACP agent on this machine{why}")
        })?);
    }
    let url = base_url
        .clone()
        .or_else(|| std::env::var("ANTHROPIC_BASE_URL").ok())
        .unwrap_or_else(|| "https://api.anthropic.com".into());
    cfg.connection = org::connection(cfg.backend, Some(&url));
    if let Some(folder) = &mut audit {
        let real =
            resolved(folder).map_err(|why| format!("--audit {}: {why}", folder.display()))?;
        let work = resolved(&cfg.workdir).unwrap_or_else(|_| cfg.workdir.clone());
        if real.starts_with(&work) || work.starts_with(&real) {
            return Err(format!(
                "--audit {}: the model could change a log kept in the project",
                folder.display()
            ));
        }
        *folder = real;
    }
    cfg.org = Arc::new(org::Org::of_run(audit, known, whose));
    if delegate {
        cfg.delegates = engines::delegates(&cfg);
    }
    if cfg.max_timeout == 0 {
        return Err("--max-timeout must be at least 1".into());
    }
    // The model may ask a shorter delay than --timeout, never a longer one (PRD 07, decision 3).
    cfg.max_async_after = if cfg.background {
        cfg.default_timeout.min(cfg.max_timeout)
    } else {
        cfg.max_timeout
    };
    if cfg.max_output_bytes > bash::MAX_OUTPUT_BYTES {
        return Err(format!(
            "--max-output-bytes must be at most {} (bash output capture)",
            bash::MAX_OUTPUT_BYTES
        ));
    }
    let docker = matches!(cfg.sandbox, sandbox::Backend::Docker(_));
    if cfg.code_mode && cfg.sandbox == sandbox::Backend::None {
        return Err("Code Mode requires an isolated Bash sandbox".into());
    }
    if npm_registry && (!cfg.sandbox.isolated() || !secrets.is_empty() || !allow_hosts.is_empty()) {
        return Err(
            "--npm-registry requires an isolated sandbox without other preset hosts or secrets"
                .into(),
        );
    }
    if (cfg.read_only || cfg.approval_socket.is_some())
        && (!cfg.sandbox.isolated()
            || npm_registry
            || !secrets.is_empty()
            || !allow_hosts.is_empty()
            || cfg.read_only && cfg.approval_socket.is_some())
    {
        return Err(
            "Plan and Auto require the bwrap or seatbelt sandbox without preset network access"
                .into(),
        );
    }
    let signed = matches!(
        cfg.backend,
        agent::BackendKind::Claude | agent::BackendKind::Codex
    );
    if !signed && cfg.fast.is_some() {
        return Err("--fast applies to the Claude and Codex backends".into());
    }
    if !signed && cfg.backend != agent::BackendKind::Grok && cfg.account_home.is_some() {
        return Err("--account-home applies to the Claude, Codex and Grok backends".into());
    }
    if cfg.backend == agent::BackendKind::Api && cfg.effort.is_some() {
        return Err("--effort applies to the Claude, Codex and Grok backends".into());
    }
    if cfg.backend == agent::BackendKind::Claude {
        // bash on the host would read ~/.claude, where Claude Code keeps the login.
        if cfg.sandbox == sandbox::Backend::None {
            return Err(
                "--sandbox none is refused with --backend claude: bash could read \
                        ~/.claude; use bwrap, seatbelt or docker:<container>"
                    .into(),
            );
        }
        if cfg.temperature.is_some() || base_url.is_some() {
            return Err("--temperature and --base-url need --backend api".into());
        }
    } else if cfg.backend == agent::BackendKind::Api
        && (cfg.session.is_some()
            || cfg.then.is_some()
            || cfg.stop_file.is_some()
            || cfg.refusal_fallback)
    {
        return Err(
            "--session-id, --resume, --then, --stop-file and --refusal-fallback need a CLI backend"
                .into(),
        );
    }
    if native_bash
        && (cfg.then.is_some()
            || cfg.refusal_fallback
            || cfg.temperature.is_some()
            || base_url.is_some())
    {
        return Err(
            "Codex, Grok and OpenCode do not support Claude continuation flags or API connection options"
                .into(),
        );
    }
    if cfg.editable_context && cfg.backend != agent::BackendKind::Api {
        return Err(
            "--editable-context requires --backend api; Claude Code owns its session".into(),
        );
    }
    if cfg.editable_context && cfg.sandbox != sandbox::Backend::Bwrap {
        return Err("--editable-context requires bwrap session mounts".into());
    }
    if cfg.cache_history && (cfg.backend != agent::BackendKind::Api || !cfg.cache) {
        return Err("--cache-history requires --backend api with caching enabled".into());
    }
    if docker && (!secrets.is_empty() || !allow_hosts.is_empty()) {
        return Err(
            "--secret and --allow-host do not apply to docker: the container \
                    has its own network"
                .into(),
        );
    }
    // A container path: never resolved on the host.
    cfg.workdir = if docker {
        Some(cfg.workdir.clone())
            .filter(|w| w.is_absolute())
            .ok_or("--workdir: an absolute path in the container")?
    } else {
        cfg.workdir
            .canonicalize()
            .map_err(|e| format!("--workdir {}: {e}", cfg.workdir.display()))?
    };
    // Where Claude Code finds it: from its working directory, the workdir (with docker, the
    // run's own folder, not known yet: absolute then). Resolved once, checked and given so.
    if let Some(home) = cfg.account_home.take() {
        let from = if home.is_absolute() {
            home.clone()
        } else if docker {
            return Err("--account-home: an absolute path with docker".into());
        } else {
            cfg.workdir.join(&home)
        };
        let real =
            resolved(&from).map_err(|why| format!("--account-home {}: {why}", home.display()))?;
        cfg.account_home = Some(real);
    }
    // Absolute: the index shows these paths to the model, whose bash runs in the
    // workdir. With docker, a relative one is under the container's workdir.
    cfg.skills_dir = match skills_dir {
        Some(dir) if docker => cfg.workdir.join(dir),
        Some(dir) => std::path::absolute(&dir).map_err(|e| format!("--skills-dir: {e}"))?,
        None => cfg.workdir.join("skills"),
    };
    cfg.journal = match journal {
        Some(path) => path,
        None => {
            // Implicit journal: the current directory, or the temp dir when the
            // current directory is inside the workdir.
            let cwd = std::env::current_dir().map_err(|e| format!("current dir: {e}"))?;
            let dir = if cwd
                .canonicalize()
                .is_ok_and(|c| c.starts_with(&cfg.workdir))
            {
                std::env::temp_dir()
            } else {
                cwd
            };
            dir.join(format!(
                "orcharness-bash-{}-{}.jsonl",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
                std::process::id()
            ))
        }
    };
    let journal_dir = match cfg.journal.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    let journal_dir = journal_dir
        .canonicalize()
        .map_err(|e| format!("--journal {}: {e}", cfg.journal.display()))?;
    if !docker && journal_dir.starts_with(&cfg.workdir) {
        return Err(format!(
            "--journal must be outside --workdir (the model could read or delete it): {} is inside; \
             pass --journal <file> outside the workdir",
            cfg.journal.display()
        ));
    }
    let raw_home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    // Both possible homes: $HOME and the account database's fallback.
    let mut homes: Vec<PathBuf> = [raw_home.clone(), os::account_home().unwrap_or_default()]
        .iter()
        .filter(|h| h.is_absolute())
        .filter_map(|h| h.canonicalize().ok())
        .collect();
    homes.dedup();
    if cfg.sandbox.isolated() && homes.is_empty() {
        return Err(format!(
            "--sandbox {}: neither $HOME nor the account's home directory resolves, so \
             the mounts cannot be checked against the CLI login stores; set HOME",
            cfg.sandbox.name()
        ));
    }
    // Writable in the sandbox, made by the run: checked below where it will be, its links
    // resolved, as the other paths the sandbox gets, and never in the project, which Plan
    // keeps read-only. The run grants it only if it is still there (`agent::run`).
    if let Some(cache) = cfg.package_cache.take() {
        let real = resolved(&cache).map_err(|why| format!("--cache {}: {why}", cache.display()))?;
        let work = resolved(&cfg.workdir).unwrap_or_else(|_| cfg.workdir.clone());
        if real.starts_with(&work) || work.starts_with(&real) {
            return Err(format!(
                "--cache {}: a package cache is never in the project",
                cache.display()
            ));
        }
        cfg.package_cache = Some(real);
    }
    // Read-only by the sandbox alone: without one, a command would write there.
    if !cfg.folders.is_empty() && !cfg.sandbox.isolated() {
        return Err("--folder needs the machine's own sandbox".into());
    }
    for folder in &mut cfg.folders {
        let real = folder.canonicalize();
        *folder = real.map_err(|e| format!("--folder {}: {e}", folder.display()))?;
        if folder.starts_with(&cfg.workdir) || cfg.workdir.starts_with(&*folder) {
            return Err(format!(
                "--folder {}: it is the project's",
                folder.display()
            ));
        }
    }
    // Read in the sandbox, by the path the model is given.
    if let Some(copies) = &mut cfg.copies {
        let real = copies.canonicalize();
        *copies = real.map_err(|e| format!("--copies {}: {e}", copies.display()))?;
        changes::settings::keep_in(copies.clone());
    }
    for home in homes.iter().filter(|_| cfg.sandbox.isolated()) {
        // The CLI homes and credentials, including legacy files behind symlinks.
        let login = home.join(".claude");
        let mut secrets = vec![login.canonicalize().unwrap_or(login.clone())];
        for directory in [".codex", ".grok"] {
            let directory = home.join(directory);
            let auth = directory.join("auth.json");
            secrets.push(directory.canonicalize().unwrap_or(directory));
            secrets.push(auth.canonicalize().unwrap_or(auth));
        }
        secrets.extend(opencode::login_paths(home));
        for entry in std::fs::read_dir(&login).into_iter().flatten().flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(".credentials")
            {
                let path = entry.path();
                secrets.push(path.canonicalize().unwrap_or(path));
            }
        }
        let mut user = vec![
            ("--workdir", &cfg.workdir),
            ("--skills-dir", &cfg.skills_dir),
        ];
        if let Some(cache) = &cfg.package_cache {
            user.push(("--cache", cache));
        }
        if let Some(copies) = &cfg.copies {
            user.push(("--copies", copies));
        }
        // Seatbelt reads the whole system but the denied roots: a login store
        // outside them (linked out of the home) is exposed wherever it lies.
        if cfg.sandbox == sandbox::Backend::Seatbelt
            && let Some(open) = secrets.iter().find(|s| sandbox::exposed(s))
        {
            return Err(format!(
                "{}: a CLI login store outside the home would be readable in the sandbox",
                open.display()
            ));
        }
        let system = sandbox::SYSTEM_DIRS
            .iter()
            .filter(|_| cfg.sandbox == sandbox::Backend::Bwrap)
            .map(|d| ("a system mount of the sandbox", Path::new(d)));
        for (flag, dir) in user
            .into_iter()
            .map(|(f, d)| (f, d.as_path()))
            .chain(system)
        {
            let dir = dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf());
            if exposes(&dir, flag.starts_with("--"), home, &raw_home, &secrets) {
                return Err(format!(
                    "{flag} {}: the sandbox would expose $HOME, ~/.claude, ~/.codex or ~/.grok (credentials, \
                     shell rc); pick a project directory",
                    dir.display()
                ));
            }
        }
        if let Some(cache) = &cfg.package_cache {
            // Written by the sandbox: never in a login, the account's home included, nor
            // holding one.
            // The account's home is already where Claude Code finds it (`resolved` above).
            let logins = secrets
                .iter()
                .map(PathBuf::as_path)
                .chain(cfg.account_home.as_deref());
            if let Some(login) = logins
                .into_iter()
                .find(|login| cache.starts_with(login) || login.starts_with(cache))
            {
                return Err(format!(
                    "--cache {}: a package cache is never in a login, nor holds one ({})",
                    cache.display(),
                    login.display()
                ));
            }
        }
    }
    cfg.policy = Arc::new(proxy::Policy {
        secrets: Vec::new(),
        allow_hosts,
        npm_registry,
    });
    Ok((cfg, url, secrets))
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "login") {
        let result = match &args[1..] {
            [engine] if engine == "opencode" => opencode::login(),
            [engine] => native::login(engine, false),
            [engine, device] if device == "device" => native::login(engine, true),
            _ => Err("usage: orcharness-bash login <claude|codex|grok|opencode> [device]".into()),
        };
        if let Err(error) = result {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
        return ExitCode::SUCCESS;
    }
    if matches!(
        args.first().map(String::as_str),
        Some("--harness-id" | "--rpc-protocol" | "--version" | "--data" | "--stdio" | "attach")
    ) {
        return match daemon::entry(&args) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("error: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("secrets-relay") {
        let mut data = Vec::new();
        let relayed = std::io::stdin()
            .read_to_end(&mut data)
            .and_then(|_| std::io::stdout().write_all(&data));
        return if relayed.is_ok() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if let [relay, socket] = &args[..]
        && relay == acp::RELAY
    {
        return match acp::relay(Path::new(socket)) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("{relay}: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("mcp") {
        return match mcp::command(&args[1..]) {
            Ok(text) => {
                // A closed pipe (`mcp call ... | head`) is the reader's choice.
                let _ = std::io::stdout().write_all(text.as_bytes());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("mcp: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("put") {
        return match folders::command(&args[1..]) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("put: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("remember") {
        return match memory::command(&args[1..]) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("remember: {error}");
                ExitCode::FAILURE
            }
        };
    }
    if args.first().map(String::as_str) == Some("docker") {
        return ExitCode::from(docker::command(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("sandbox-init") {
        return match sandbox::init(&args[1..]) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("sandbox-init: {e}");
                ExitCode::FAILURE
            }
        };
    }
    let (mut cfg, base_url, specs) = match parse(&args) {
        Ok(parsed) => parsed,
        Err(e) => {
            eprintln!("error: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let names: Vec<String> = specs.iter().map(|(n, _)| n.clone()).collect();
    let api = cfg.backend == agent::BackendKind::Api;
    let cred = if api { KEY_VAR } else { claude::TOKEN_VAR };
    let mut values = match read_secrets(cred, api, &names) {
        Ok(values) => values.into_iter(),
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    };
    let credential = values.next().unwrap_or_default();
    cfg.policy = Arc::new(proxy::Policy {
        secrets: specs
            .into_iter()
            .zip(values)
            .map(|((name, hosts), value)| proxy::Secret { name, value, hosts })
            .collect(),
        allow_hosts: cfg.policy.allow_hosts.clone(),
        npm_registry: cfg.policy.npm_registry,
    });
    let mut backend: Box<dyn agent::Backend> = match cfg.backend {
        agent::BackendKind::Claude => Box::new(claude::Claude {
            token: credential.clone(),
        }),
        agent::BackendKind::Codex => Box::new(native::Codex),
        agent::BackendKind::Grok => Box::new(native::Grok),
        agent::BackendKind::OpenCode => Box::<opencode::OpenCode>::default(),
        agent::BackendKind::Acp => Box::new(acp::Acp),
        #[cfg(feature = "api")]
        agent::BackendKind::Api => match api::Client::new(&base_url, credential.clone()) {
            Ok(client) => Box::new(client),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(2);
            }
        },
        #[cfg(not(feature = "api"))]
        agent::BackendKind::Api => unreachable!("refused by parse: {base_url}"),
    };
    acp::keep_run(&cfg);
    if std::env::var_os(daemon::WATCH_PARENT).is_some() {
        os::follow_parent(cfg.stop_file.as_deref());
    }
    eprintln!("journal: {}", cfg.journal.display());
    match agent::run(&cfg, backend.as_mut(), &credential) {
        Ok((stop, summary)) => {
            println!("{summary}");
            match stop.as_str() {
                "end_turn" | "stop_sequence" | "stopped" => ExitCode::SUCCESS,
                "max_turns" | "max_tool_calls" => ExitCode::from(3),
                _ => ExitCode::FAILURE,
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(extra: &[&str]) -> Vec<String> {
        let tmp = std::env::temp_dir();
        let base = ["run", "--task", "t", "--workdir", tmp.to_str().unwrap()];
        base.iter().chain(extra).map(|s| s.to_string()).collect()
    }

    #[test]
    fn npm_registry_is_explicit_and_never_combines_with_plan_auto_or_secrets() {
        assert!(!parse(&args(&[])).unwrap().0.policy.npm_registry);
        let cfg = parse(&args(&["--npm-registry"])).unwrap().0;
        assert!(cfg.policy.npm_registry && cfg.policy.allow_hosts.is_empty());
        assert!(cfg.policy.prompt_note(false).contains(proxy::NPM_REGISTRY));
        for flags in [
            &["--npm-registry", "--read-only-project"][..],
            &["--npm-registry", "--approval-socket", "approval.sock"],
            &["--npm-registry", "--secret", "KEY=registry.npmjs.org"],
            &["--npm-registry", "--allow-host", "registry.npmjs.org"],
            &["--npm-registry", "--sandbox", "docker:container"],
        ] {
            assert!(parse(&args(flags)).is_err(), "{flags:?}");
        }
    }

    #[test]
    fn code_mode_is_opt_in_and_never_uses_an_unisolated_shell() {
        assert!(!parse(&args(&[])).unwrap().0.code_mode);
        let cfg = parse(&args(&["--code-mode", "--read-only-project"]))
            .unwrap()
            .0;
        assert!(cfg.code_mode && cfg.read_only);
        assert!(
            parse(&args(&["--code-mode", "--sandbox", "none"]))
                .err()
                .unwrap()
                .contains("isolated")
        );
    }

    #[test]
    fn outputs_background_and_view_media_are_on_unless_turned_off() {
        let on = |c: &agent::Config| (c.keep_outputs, c.background, c.view_media);
        assert_eq!(on(&parse(&args(&[])).unwrap().0), (true, true, true));
        let off = ["--no-keep-outputs", "--no-background", "--no-view-media"];
        assert_eq!(on(&parse(&args(&off)).unwrap().0), (false, false, false));
        assert!(parse(&args(&["--keep-outputs"])).is_err());
    }

    #[test]
    fn async_after_is_capped_at_the_default_unless_no_background() {
        let cap = |a: &[&str]| parse(&args(a)).unwrap().0.max_async_after;
        assert_eq!(cap(&[]), 120);
        assert_eq!(cap(&["--timeout", "30"]), 30);
        assert_eq!(cap(&["--no-background"]), 600);
    }

    #[test]
    fn zero_max_timeout_is_refused() {
        let err = parse(&args(&["--max-timeout", "0"])).err().unwrap();
        assert!(err.contains("--max-timeout"));
    }

    #[test]
    fn max_output_bytes_above_capture_is_refused() {
        let too_big = (bash::MAX_OUTPUT_BYTES + 1).to_string();
        let err = parse(&args(&["--max-output-bytes", &too_big]))
            .err()
            .unwrap();
        assert!(err.contains("--max-output-bytes"));
        let max = bash::MAX_OUTPUT_BYTES.to_string();
        assert!(parse(&args(&["--max-output-bytes", &max])).is_ok());
    }

    #[test]
    fn task_file_is_read_and_a_missing_one_refused() {
        let file = std::env::temp_dir().join(format!("lh-task-{}.md", std::process::id()));
        std::fs::write(&file, "Do X\nthen Y").unwrap();
        let tmp = std::env::temp_dir();
        let run = |task: &str| {
            let a = [
                "run",
                "--task-file",
                task,
                "--workdir",
                tmp.to_str().unwrap(),
            ];
            parse(&a.map(String::from))
        };
        assert_eq!(run(file.to_str().unwrap()).unwrap().0.task, "Do X\nthen Y");
        std::fs::remove_file(&file).unwrap();
        assert!(
            run(file.to_str().unwrap())
                .err()
                .unwrap()
                .contains("--task-file")
        );
    }

    #[test]
    fn relative_skills_dir_becomes_absolute() {
        let (cfg, _, _) = parse(&args(&["--skills-dir", "rel/skills"])).unwrap();
        assert_eq!(cfg.backend, agent::BackendKind::Claude);
        assert_eq!(
            cfg.skills_dir,
            std::env::current_dir().unwrap().join("rel/skills")
        );
    }

    #[test]
    fn home_workdir_is_refused_in_bwrap_only() {
        let home = std::env::var("HOME").unwrap();
        let base = ["run", "--task", "t", "--journal", "/tmp/lh-home.jsonl"];
        let with = |extra: &[&str]| -> Vec<String> {
            base.iter()
                .chain(["--workdir", home.as_str()].iter())
                .chain(extra)
                .map(|s| s.to_string())
                .collect()
        };
        assert!(parse(&with(&[])).err().unwrap().contains("$HOME"));
        assert!(parse(&with(&["--sandbox", "docker:c"])).is_ok());
    }

    #[test]
    fn bwrap_mounts_never_reach_the_claude_login() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        // A link to $HOME is mounted as $HOME; ~/.claude and what holds $HOME likewise.
        let link = std::env::temp_dir().join(format!("lh-home-link-{}", std::process::id()));
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let inside = home.join(".claude/skills");
        let parent = home.parent().unwrap();
        let tmp = std::env::temp_dir().join(format!("lh-login-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        for (flag, dir) in [
            ("--skills-dir", link.as_path()),
            ("--skills-dir", inside.as_path()),
            ("--skills-dir", parent),
            ("--workdir", link.as_path()),
        ] {
            let a = [
                "run",
                "--task",
                "t",
                "--journal",
                "/tmp/lh-login.jsonl",
                "--workdir",
                tmp.to_str().unwrap(),
                flag,
                dir.to_str().unwrap(),
            ];
            let err = parse(&a.map(String::from)).err();
            assert!(
                err.as_ref().is_some_and(|e| e.contains("~/.claude")),
                "{flag} {dir:?}: {err:?}"
            );
        }
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_dir(&tmp).unwrap();
    }

    #[test]
    fn a_credentials_file_is_checked_against_every_mount() {
        let p = |s: &str| PathBuf::from(s);
        let home = p("/home/u");
        let login = |file: &str| [p("/home/u/.claude"), p(file)];
        let ours = login("/home/u/.claude/.credentials.json");
        assert!(!exposes(&p("/work"), true, &home, &home, &ours));
        assert!(!exposes(&p("/opt"), false, &home, &home, &ours));
        // The file alone linked into a mounted directory.
        let linked = login("/data/creds/.credentials.json");
        assert!(exposes(&p("/data"), true, &home, &home, &linked));
        // ~/.claude or its file under /opt, which bwrap always mounts.
        let opt = login("/opt/login/.credentials.json");
        assert!(exposes(&p("/opt"), false, &home, &home, &opt));
        assert!(!exposes(&p("/usr"), false, &home, &home, &opt));
        // Under /opt but inside the $HOME the sandbox empties: hidden.
        let opt_home = p("/opt/u");
        let inside = [p("/opt/u/.claude"), p("/opt/u/.claude/.credentials.json")];
        assert!(!exposes(&p("/opt"), false, &opt_home, &opt_home, &inside));
        // A $HOME of `/` gets no tmpfs, nor an unset one.
        assert!(exposes(&p("/opt"), false, &p("/"), &p("/"), &opt));
        assert!(exposes(&p("/opt"), false, &opt_home, &p(""), &inside));
    }

    #[test]
    fn claude_backend_refuses_host_bash_and_api_options() {
        for extra in [
            &["--sandbox", "none"][..],
            &["--temperature", "0.5"],
            &["--base-url", "https://x.example"],
        ] {
            assert!(parse(&args(extra)).is_err(), "{extra:?}");
        }
        let api = parse(&args(&["--backend", "api", "--sandbox", "none"]));
        assert_eq!(api.is_ok(), cfg!(feature = "api"));
    }

    #[test]
    fn cache_ttl_defaults_to_5m_and_effort_applies_to_cli_backends() {
        let (cfg, _, _) = parse(&args(&[])).unwrap();
        assert_eq!((cfg.cache_ttl.as_str(), cfg.effort), ("5m", None));
        let (cfg, _, _) = parse(&args(&["--cache-ttl", "1h", "--effort", "low"])).unwrap();
        assert_eq!(
            (cfg.cache_ttl.as_str(), cfg.effort.as_deref()),
            ("1h", Some("low"))
        );
        for backend in ["codex", "grok"] {
            let (cfg, _, _) = parse(&args(&["--backend", backend, "--effort", "high"])).unwrap();
            assert_eq!(cfg.effort.as_deref(), Some("high"));
        }
        for bad in [
            &["--cache-ttl", "10m"][..],
            &["--effort", "--max"],
            &["--effort", ""],
        ] {
            assert!(parse(&args(bad)).is_err(), "{bad:?}");
        }
        let api = ["--backend", "api", "--sandbox", "none", "--effort", "high"];
        let err = parse(&args(&api)).err().unwrap();
        let expected = if cfg!(feature = "api") {
            "--effort applies"
        } else {
            "api"
        };
        assert!(err.contains(expected), "{err}");
    }

    #[test]
    fn session_flags_take_a_uuid_and_exclude_each_other() {
        let id = "0b5e2c1a-7f3d-4e8b-9a6c-2d1f0e9b8c7a";
        assert_eq!(parse(&args(&[])).unwrap().0.session, None);
        let (cfg, _, _) = parse(&args(&["--resume", id, "--then", "continue"])).unwrap();
        assert_eq!((cfg.session.as_deref(), cfg.resume), (Some(id), true));
        let both = parse(&args(&["--session-id", id, "--resume", id]));
        assert!(both.err().unwrap().contains("exclude"));
        assert!(parse(&args(&["--session-id", "../x"])).is_err());
    }

    #[test]
    fn refusal_fallback_is_off_by_default_and_claude_only() {
        assert!(!parse(&args(&[])).unwrap().0.refusal_fallback);
        assert!(
            parse(&args(&["--refusal-fallback"]))
                .unwrap()
                .0
                .refusal_fallback
        );
        let api = [
            "--backend",
            "api",
            "--sandbox",
            "none",
            "--refusal-fallback",
        ];
        let err = parse(&args(&api)).err().unwrap();
        let expected = if cfg!(feature = "api") {
            "--refusal-fallback need"
        } else {
            "api"
        };
        assert!(err.contains(expected), "{err}");
    }

    #[test]
    fn docker_sandbox_takes_a_container_path_and_no_secret() {
        let docker = |extra: &[&str]| {
            let base = [
                "run",
                "--task",
                "t",
                "--workdir",
                "/app",
                "--sandbox",
                "docker:trial-1",
            ];
            parse(
                &base
                    .iter()
                    .chain(extra)
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        let (cfg, _, _) = docker(&["--journal", "/tmp/lh-docker.jsonl"]).unwrap();
        assert_eq!(cfg.sandbox, sandbox::Backend::Docker("trial-1".into()));
        assert_eq!(cfg.workdir, PathBuf::from("/app"));
        assert_eq!(cfg.skills_dir, PathBuf::from("/app/skills"));
        // A relative skills dir is a container path too, never the host's.
        let (cfg, _, _) =
            docker(&["--journal", "/tmp/lh-docker.jsonl", "--skills-dir", "sk"]).unwrap();
        assert_eq!(cfg.skills_dir, PathBuf::from("/app/sk"));
        assert!(docker(&["--allow-host", "pypi.org"]).is_err());
        for bad in [
            "docker:",
            "docker:-x",
            "docker:u@",
            "docker:a@b@c",
            "docker:-u@c",
            "docker:c d",
        ] {
            assert!(parse(&args(&["--sandbox", bad])).is_err(), "{bad}");
        }
        let user = parse(&args(&["--sandbox", "docker:1000:1000@trial-1"]));
        assert_eq!(
            user.unwrap().0.sandbox,
            sandbox::Backend::Docker("1000:1000@trial-1".into())
        );
    }

    #[test]
    fn secret_and_host_options() {
        let (cfg, _, secrets) = parse(&args(&[
            "--secret",
            "GH_TOKEN=API.github.com,uploads.github.com",
            "--allow-host",
            "pypi.org",
        ]))
        .unwrap();
        assert_eq!(secrets[0].0, "GH_TOKEN");
        assert_eq!(secrets[0].1, ["api.github.com", "uploads.github.com"]);
        assert_eq!(cfg.policy.allow_hosts, ["pypi.org"]);
        assert_eq!(cfg.sandbox, sandbox::Backend::native());
        for bad in [
            "ANTHROPIC_API_KEY=a.b",
            "CLAUDE_CODE_OAUTH_TOKEN=a.b",
            "PATH=a.b",
            "https_proxy=a.b",
            "X=",
            "X=a.b/c",
            "1X=a.b",
            "NOEQ",
        ] {
            assert!(parse(&args(&["--secret", bad])).is_err(), "{bad} accepted");
        }
        for (a, b) in [("A", "A"), ("GH", "GH_TOKEN"), ("GH_TOKEN", "GH")] {
            let both = [
                "--secret",
                &format!("{a}=x.y"),
                "--secret",
                &format!("{b}=z.y"),
            ];
            let err = parse(&args(&both)).err().unwrap();
            assert!(err.contains("clashes"), "{err}");
        }
    }

    /// The bench's prompts, for each sandbox and the flags it may give, as a161c85 wrote them
    /// (FNV-1a digests of its whole system prompt, taken by running a161c85's own code on the
    /// same project): a run without `--user-rules` has no word of the daemon's sessions.
    #[test]
    fn a_bench_prompt_is_a161c85_s_to_the_byte() {
        let dir = std::env::temp_dir().join(format!("ob-bench-prompt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("skills/deploy")).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Be terse.\n").unwrap();
        let skill = "---\nname: deploy\ndescription: How to deploy.\n---\n";
        std::fs::write(dir.join("skills/deploy/SKILL.md"), skill).unwrap();
        let fnv = |text: &str| agent::fnv1a64(text.as_bytes());
        let docker = || sandbox::Backend::Docker("c".into());
        let cases: [(sandbox::Backend, &[&str], &str); 7] = [
            (sandbox::Backend::Bwrap, &[], "47679fecd72ecffa"),
            (sandbox::Backend::Seatbelt, &[], "47679fecd72ecffa"),
            (docker(), &[], "54d35895c1593cf4"),
            (sandbox::Backend::None, &[], "54d35895c1593cf4"),
            (
                sandbox::Backend::Bwrap,
                &["--npm-registry"],
                "b6dae00212534b19",
            ),
            (
                docker(),
                &["--allow-host", "example.com"],
                "107a1fdc7123f15e",
            ),
            (
                sandbox::Backend::Seatbelt,
                &["--read-only-project"],
                "3328b7fa146c3426",
            ),
        ];
        let mut seen = Vec::new();
        for (backend, flags, digest) in cases {
            let mut cfg = parse(&args(flags)).unwrap().0;
            (cfg.workdir, cfg.skills_dir) = (dir.clone(), dir.join("skills"));
            cfg.sandbox = backend;
            let failed = Some("closed");
            let (system, _) =
                agent::system_prompt(&cfg, &mut crate::context::Host, failed).unwrap();
            seen.push(format!("{} {flags:?} {}", cfg.sandbox.name(), fnv(&system)));
            assert_eq!(fnv(&system), digest, "{seen:#?}\n{system}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Where a cache will be is checked, through links, even when none of its folders exist.
    #[test]
    fn a_package_cache_is_checked_where_its_links_lead() {
        let root = std::env::temp_dir().join(format!("ob-cache-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let work = root.join("project");
        std::fs::create_dir_all(&work).unwrap();
        let link = |name: &str, to: &Path| {
            std::os::unix::fs::symlink(to, root.join(name)).unwrap();
            root.join(name).join("a/b")
        };
        let parsed = |cache: &Path| {
            let flags = [
                "run",
                "--task",
                "t",
                "--workdir",
                work.to_str().unwrap(),
                "--cache",
            ];
            let args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
            let args = [args, vec![cache.to_str().unwrap().to_owned()]].concat();
            parse(&args).map(|parsed| parsed.0.package_cache)
        };
        let error = parsed(&link("to-project", &work)).unwrap_err();
        assert!(error.contains("never in the project"), "{error}");
        let error = parsed(&link("nowhere", &root.join("gone"))).unwrap_err();
        assert!(error.contains("leads nowhere"), "{error}");
        let login = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".claude");
        if login.is_dir() {
            let error = parsed(&link("to-login", &login)).unwrap_err();
            assert!(error.contains("expose $HOME"), "{error}");
        }
        // Every login, the account's home of `--account-home` included, both ways.
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let error = parsed(&home.join(".codex/cache")).unwrap_err();
        assert!(error.contains("never in a login"), "{error}");
        let account = root.join("logins/account");
        let with_account = |cache: &Path| {
            let flags = ["run", "--task", "t", "--workdir", work.to_str().unwrap()];
            let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
            args.extend(["--account-home".into(), account.to_str().unwrap().into()]);
            args.extend(["--cache".into(), cache.to_str().unwrap().into()]);
            parse(&args).map(drop)
        };
        for cache in [account.join("cache"), root.join("logins")] {
            let error = with_account(&cache).unwrap_err();
            assert!(error.contains("never in a login"), "{cache:?}: {error}");
        }
        assert!(with_account(&root.join("cache")).is_ok());
        // A relative account home is where Claude Code finds it, from the workdir.
        let relative = |cache: &Path| {
            let flags = ["run", "--task", "t", "--workdir", work.to_str().unwrap()];
            let mut args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
            args.extend(["--account-home".into(), "../logins/account".into()]);
            args.extend(["--cache".into(), cache.to_str().unwrap().into()]);
            parse(&args).map(|parsed| parsed.0.account_home)
        };
        let error = relative(&account.join("cache")).unwrap_err();
        assert!(error.contains("never in a login"), "{error}");
        let home = relative(&root.join("cache")).unwrap().unwrap();
        assert_eq!(home, root.canonicalize().unwrap().join("logins/account"));
        let fine = parsed(&root.join("cache/a")).unwrap().unwrap();
        assert_eq!(fine, root.canonicalize().unwrap().join("cache/a"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// The sessions' package cache is checked as the other paths the sandbox gets.
    #[test]
    fn a_package_cache_is_never_the_home_a_login_or_the_project() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let tmp = std::env::temp_dir();
        let inside = tmp.join("cache");
        for (cache, why) in [
            (home.as_path(), "expose $HOME"),
            (&home.join(".claude/cache"), "expose $HOME"),
            (inside.as_path(), "never in the project"),
        ] {
            let error = parse(&args(&["--cache", cache.to_str().unwrap()])).err();
            assert!(
                error.as_deref().is_some_and(|e| e.contains(why)),
                "{cache:?}: {error:?}"
            );
        }
        let outside = home.join("Library/Caches/ob-test-cache");
        let parsed = parse(&args(&["--cache", outside.to_str().unwrap()]));
        assert!(parsed.is_ok(), "{:?}", parsed.err());
    }

    /// A user's session is not asked for few calls (a whole project went into two, 21/12/2026)
    /// and is told that localhost works; the rest of the bench's words stay.
    #[test]
    fn a_session_s_prompt_asks_for_no_fewer_calls_and_says_what_localhost_does() {
        let (bench, session) = (
            crate::context::base_prompt(true, false),
            crate::context::base_prompt(true, true),
        );
        let few = " Use as few bash calls as possible: group inspection in one call, and edit \
            then run the tests in the same call.";
        let prefer = "Prefer short, non-interactive commands";
        // What each answers at the end differs too (`context::SESSION_ANSWER`).
        let until_answer = |prompt: &str| {
            let end = prompt
                .find("nor to say so. ")
                .expect("the end of the shared words");
            prompt[..end].to_owned()
        };
        assert_eq!(
            until_answer(&bench)
                .replacen(few, "", 1)
                .replacen(prefer, "Prefer non-interactive commands", 1)
                // Its engine may have sub-agents and a web search too (PRD 08).
                .replacen(
                    "Your only tool is `bash`",
                    "You act on this machine with `bash`",
                    1
                ),
            until_answer(&session)
        );
        for kept in [
            "long outputs are truncated.",
            "Do not reread a file you just wrote",
        ] {
            assert!(session.contains(kept), "{kept}");
        }
        let mut cfg = parse(&args(&[])).unwrap().0;
        (cfg.user_rules, cfg.sandbox) = (true, sandbox::Backend::Bwrap);
        let note = agent::note(&cfg, None);
        assert_eq!(
            note,
            "The sandbox has no network access beyond localhost.\n"
        );
        cfg.sandbox = sandbox::Backend::Seatbelt;
        let note = agent::note(&cfg, Some("closed"));
        assert!(note.contains("`/tmp` is not writable") && note.contains("localhost: closed."));
    }
}
