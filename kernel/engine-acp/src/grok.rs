//! Grok (<https://docs.x.ai/build>): its official program, over ACP (`grok agent stdio`), with
//! orcharness's kernel as its only tools.
//!
//! The program signs in, keeps its login and renews it, in the `GROK_HOME` of the account
//! ([`home`]) or, for the login of the machine's own CLI, in the file that CLI keeps it in
//! (`GROK_AUTH_PATH`, [`AcpConfig::borrowed_login`]): orcharness reads neither. Who is signed in
//! and the plan's usage limit are asked of the program ([`status`]).
//!
//! What keeps it on orcharness's tools, as its contract test checks it (`tests/grok.rs`):
//! - its profile ([`PROFILE`]) leaves the model the two tools that reach an MCP server. It is
//!   given on the command line, not with the session: a session loaded again takes back every
//!   tool of its own otherwise;
//! - the MCP servers, hooks, skills, rules and agents that it reads from Claude Code's and
//!   Cursor's configuration are off, and its `HOME` is a folder of its own;
//! - its session opens in an empty folder, and its sandbox reads nothing of the project: what
//!   it would do by itself reaches nothing;
//! - a tool that is not the kernel's, or an MCP server that is not orcharness's, ends the
//!   session ([`strayed`]).
use crate::rpc::{self, AgentProcess};
use crate::{catalog, program_on_path, setup, AcpAgent, AcpConfig, AgentEnv, MCP_SERVER};
use orcharness_kernel_core::compat::validation::Contract;
use orcharness_kernel_core::contract_source;
use serde_json::{json, Value};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// The version its contract test validated (`tests/grok.rs`).
pub const GROK_VERSION: &str = "1.0.116";
/// Program given by the tests, or by a user who keeps several versions.
pub const PROGRAM_ENV: &str = "ORCHARNESS_KERNEL_GROK";

/// Grok, one entry for all its accounts: each has a folder ([`AcpConfig::work_dir`]).
pub static GROK: AcpAgent = AcpAgent {
    found: None,
    id: "grok",
    name: "Grok",
    logo: "grok",
    program,
    args: &[
        "agent",
        "--no-leader",
        "--agent-profile",
        PROFILE_FILE,
        "stdio",
    ],
    agent_name: "Grok",
    version: GROK_VERSION,
    env,
    loopback: false,
    setup: None,
};

/// The model-free suite that validates an installed Grok.
pub static CONTRACT: Contract = Contract::new(
    "orcharness-kernel-engine-acp",
    "grok",
    "ORCHARNESS_KERNEL_GROK_CONTRACT_VERSION",
    &[
        contract_source!("src/bridge/fifo.rs"),
        contract_source!("src/bridge/mod.rs"),
        contract_source!("src/catalog.rs"),
        contract_source!("src/check.rs"),
        contract_source!("src/client.rs"),
        contract_source!("src/engine/mod.rs"),
        contract_source!("src/engine/tests.rs"),
        contract_source!("src/engine/turn.rs"),
        contract_source!("src/grok.rs"),
        contract_source!("src/lib.rs"),
        contract_source!("src/machine.rs"),
        contract_source!("src/mcp.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/agy.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/mod.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/permission.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/tree.rs"),
        #[cfg(feature = "agy")]
        contract_source!("src/native/turn.rs"),
        contract_source!("src/opencode.rs"),
        contract_source!("src/opencode-read.ts"),
        contract_source!("src/opencode/cleanup.rs"),
        contract_source!("src/rpc.rs"),
        contract_source!("src/setup.rs"),
        contract_source!("tests/grok.rs"),
    ],
);

/// Whether the engine sandbox of this system keeps Grok from the login of the machine's own
/// CLI: it saves it by a rename in `~/.grok`, which Landlock grants whole or not at all.
pub fn cli_unconfinable(sandboxed: bool) -> bool {
    cfg!(windows) || cfg!(target_os = "linux") && sandboxed
}

/// Why the CLI's login starts nothing here, and the way in.
pub const CLI_UNCONFINABLE_REASON: &str =
    "the sign-in of the machine's Grok CLI stays out of the engine sandbox on this system: \
     sign in once to an account of this app, or pick another account";

const PROFILE_FILE: &str = "orcharness-agent.md";
/// Its two tools that reach the MCP servers of the session.
const TOOLS: [&str; 2] = [LISTING, "use_tool"];
/// The one that lists the tools of the MCP servers with their arguments, and runs none.
const LISTING: &str = "search_tool";
/// `tools` alone is not enough: a name it does not know there brings its whole set back.
const PROFILE: &str = "---
name: orcharness
description: Works through the kernel only
prompt_mode: full
tools: [search_tool, use_tool]
disallowedTools: [run_terminal_command, read_file, search_replace, list_dir, grep, \
kill_command_or_subagent, todo_write, get_command_or_subagent_output, wait_commands_or_subagents, \
monitor, workflow, spawn_subagent, scheduler_create, scheduler_delete, scheduler_list, \
enter_plan_mode, exit_plan_mode, ask_user_question, send_feedback, web_search, web_fetch, \
image_gen, image_edit, image_to_video, reference_to_video, write, Agent]
agentsMd: false
discoverSkills: false
injectDefaultTools: false
---
Follow the system prompt.
";

/// Off: what it reads of other programs' configuration, its updates, its telemetry, and the memory it
/// keeps from one session to the next: on by default, it would carry what a session read into every
/// later one, unseen by the harness.
const ENV: [(&str, &str); 13] = [
    ("GROK_CLAUDE_HOOKS_ENABLED", "0"),
    ("GROK_CLAUDE_MCPS_ENABLED", "0"),
    ("GROK_CLAUDE_SKILLS_ENABLED", "0"),
    ("GROK_CLAUDE_RULES_ENABLED", "0"),
    ("GROK_CLAUDE_AGENTS_ENABLED", "0"),
    ("GROK_CURSOR_HOOKS_ENABLED", "0"),
    ("GROK_CURSOR_MCPS_ENABLED", "0"),
    ("GROK_CURSOR_SKILLS_ENABLED", "0"),
    ("GROK_CURSOR_RULES_ENABLED", "0"),
    ("GROK_CURSOR_AGENTS_ENABLED", "0"),
    ("GROK_DISABLE_AUTOUPDATER", "1"),
    ("GROK_TELEMETRY_ENABLED", "0"),
    ("GROK_MEMORY", "0"),
];

fn program(_: &Path) -> OsString {
    match std::env::var_os(PROGRAM_ENV).filter(|named| !named.is_empty()) {
        Some(named) => named,
        None => program_on_path("grok"),
    }
}

/// The `GROK_HOME` of the account whose folder is `work_dir`.
pub fn home(work_dir: &Path) -> PathBuf {
    work_dir.join("home")
}

/// Where the program keeps the login of the account whose `GROK_HOME` is `home`: never opened
/// here. Signed out, it leaves an empty object.
pub fn login_file(home: &Path) -> Option<PathBuf> {
    let file = home.join("auth.json");
    let kept = std::fs::metadata(&file).is_ok_and(|info| info.is_file() && info.len() > 4);
    kept.then_some(file)
}

fn env(work_dir: &Path) -> std::io::Result<AgentEnv> {
    let (home, user) = (home(work_dir), work_dir.join("user"));
    for dir in [&home, &user] {
        std::fs::create_dir_all(dir)?;
        orcharness_kernel_platform::restrict_dir(dir)?;
    }
    let profile = work_dir.join(PROFILE_FILE);
    if std::fs::read_to_string(&profile).ok().as_deref() != Some(PROFILE) {
        std::fs::write(&profile, PROFILE)?;
    }
    let mut env: AgentEnv = vec![
        ("GROK_HOME".into(), home.into_os_string()),
        ("HOME".into(), user.into_os_string()),
    ];
    env.extend(ENV.map(|(name, value)| (name.into(), value.into())));
    Ok(env)
}

/// Who answered `initialize`, as other agents say it (`agentInfo`).
pub(crate) fn info(answer: &Value) -> Value {
    let meta = &answer["_meta"];
    let name = (meta["grokShell"] == true).then_some(GROK.agent_name);
    json!({ "name": name, "version": meta["agentVersion"] })
}

/// What `session/new` takes besides: orcharness's instructions as the whole system prompt, and
/// no judge of its own on the calls, which the kernel's cards decide.
pub(crate) fn session_meta(instructions: &str) -> Value {
    json!({ "yoloMode": true, "systemPromptOverride": format!(
        "{instructions}\n\nThe tools are those of the MCP server `{MCP_SERVER}`. Call one with \
         `use_tool`: `tool_name` is `{MCP_SERVER}__run_code` and `tool_input` its arguments, \
         such as {{\"code\": \"…\"}}. `search_tool` gives the others' arguments."
    ) })
}

/// Why the session cannot go on: a tool of its own, or an MCP server that is not orcharness's.
pub(crate) fn strayed(method: &str, params: &Value) -> Option<String> {
    let strange = |what: &str, name: &str| {
        Some(format!(
            "{} used {what} that is not orcharness's ({name}): session stopped",
            GROK.name
        ))
    };
    if method.ends_with("x.ai/mcp/servers_updated") {
        let servers = params["mcpServers"].as_array()?;
        let names = servers.iter().map(|server| {
            let name = server["name"].as_str().or(server.as_str());
            name.unwrap_or("unnamed")
        });
        let other = names.into_iter().find(|name| *name != MCP_SERVER)?;
        return strange("an MCP server", other);
    }
    let update = &params["update"];
    let tool = update["_meta"]["x.ai/tool"]["name"].as_str()?;
    if !TOOLS.contains(&tool) {
        return strange("a tool", tool);
    }
    let called = update["rawInput"]["tool_name"].as_str()?;
    match called.split_once("__") {
        Some((MCP_SERVER, _)) => None,
        // Asked for through the other of the two, which it does now and then.
        None if called == LISTING => None,
        _ => strange("a tool", called),
    }
}

/// Who is signed in, as the program says it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
    /// Whether it has a login it can use.
    pub connected: bool,
    /// The account's address.
    pub email: Option<String>,
    /// Its organization, or its team.
    pub organization: Option<String>,
    /// Its answer about the plan's usage limit, or why there is none.
    pub billing: Option<Result<Value, String>>,
}

/// Asks the program who is signed in, and with `billing` where the plan's usage limit stands.
/// No session opens and nothing is sent to a model.
pub fn status(config: &AcpConfig, billing: bool) -> Result<Status, String> {
    let mut config = config.clone();
    // As the accounts of the other engines are read: a command of the program, no model.
    config.sandbox = None;
    let command = config.command().map_err(|e| e.to_string())?;
    let (sender, receiver) = rpc::channel();
    let mut process = AgentProcess::spawn(command, sender, receiver).map_err(|e| e.to_string())?;
    catalog::initialize(&mut process, &config)?;
    let timeout = config.request_timeout;
    let mut ask = |method| process.request(method, json!({}), timeout);
    let read = ask("_x.ai/auth/info").map_err(|e| e.to_string())?;
    if read["methodId"].is_null() {
        return Ok(Status::default());
    }
    let text = |key: &str| read[key].as_str().map(str::to_owned);
    Ok(Status {
        connected: true,
        email: text("email"),
        organization: text("organizationName").or_else(|| text("teamName")),
        billing: billing.then(|| ask("_x.ai/billing").map_err(|e| e.to_string())),
    })
}

/// The page to open and the code to confirm there.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceCode {
    /// The page of xAI.
    pub url: String,
    /// The code it shows.
    pub code: String,
}

/// What `grok login --device-auth` prints: `…/device?user_code=<code>`, an xAI page alone.
fn device_code(line: &str) -> Option<DeviceCode> {
    let url = line.trim();
    let rest = url.strip_prefix("https://")?;
    let (host, _) = rest.split_once('/')?;
    let (_, code) = url.split_once("user_code=")?;
    let code = code.split('&').next()?;
    let valid = (host == "x.ai" || host.ends_with(".x.ai"))
        && !url.contains(char::is_whitespace)
        && (4..=32).contains(&code.len())
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    valid.then(|| DeviceCode {
        url: url.to_owned(),
        code: code.to_owned(),
    })
}

/// Signs the account in with the program's own device flow, until xAI confirms it. `on_code`
/// gets the page and its code; `cancelled` stops the program.
pub fn login(
    config: &AcpConfig,
    timeout: Duration,
    cancelled: impl Fn() -> bool,
    on_code: impl Fn(&DeviceCode),
) -> Result<(), String> {
    let text = |error: std::io::Error| error.to_string();
    let mut command = config
        .side_command(&["login", "--device-auth"])
        .map_err(text)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(text)?;
    // 1.0.116 prints the page on its error output, and nothing on the other.
    let outputs: [Box<dyn Read + Send>; 2] = [
        Box::new(child.stdout.take().expect("piped")),
        Box::new(child.stderr.take().expect("piped")),
    ];
    let (send, lines) = mpsc::channel();
    for output in outputs {
        let send = send.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
    }
    drop(send);
    let deadline = Instant::now() + timeout;
    let mut stop = |why: &str| {
        let _ = child.kill();
        let _ = child.wait();
        Err(why.to_owned())
    };
    loop {
        if cancelled() {
            return stop("Grok sign-in was cancelled.");
        }
        if Instant::now() >= deadline {
            return stop("Grok sign-in took too long. Try again.");
        }
        match lines.recv_timeout(Duration::from_millis(100)) {
            Ok(line) => {
                if let Some(code) = device_code(&line) {
                    on_code(&code);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            // It closed its outputs: it is over.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let ended = child.wait().map_err(text)?;
    match ended.success() && login_file(&home(&config.work_dir)).is_some() {
        true => Ok(()),
        false => Err("Grok did not complete the sign-in. Try again.".into()),
    }
}

/// Signs the account out, with the program's own command.
pub fn logout(config: &AcpConfig) -> Result<(), String> {
    let command = config
        .side_command(&["logout"])
        .map_err(|e| e.to_string())?;
    let output = setup::run(command, Duration::from_secs(30)).map_err(|e| e.to_string())?;
    match output.status.success() && login_file(&home(&config.work_dir)).is_none() {
        true => Ok(()),
        false => Err("Grok did not sign this account out. Try again.".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_page_of_xai_with_its_code_is_shown() {
        let page = "  https://accounts.x.ai/oauth2/device?user_code=ABCD-1234";
        let code = device_code(page).unwrap();
        assert_eq!(code.code, "ABCD-1234");
        assert_eq!(code.url, page.trim());
        for other in [
            "https://accounts.x.ai.example/device?user_code=ABCD-1234",
            "http://accounts.x.ai/device?user_code=ABCD-1234",
            "https://accounts.x.ai/oauth2/device",
            "https://accounts.x.ai/device?user_code=A B",
            "ABCD-1234",
        ] {
            assert_eq!(device_code(other), None, "{other}");
        }
    }

    #[test]
    fn a_tool_or_a_server_of_its_own_ends_the_session() {
        let call = |tool: &str, input: Value| {
            let update = json!({ "sessionUpdate": "tool_call", "toolCallId": "t",
                "rawInput": input, "_meta": { "x.ai/tool": { "name": tool } } });
            strayed("session/update", &json!({ "update": update }))
        };
        assert_eq!(call("search_tool", json!({ "query": "run" })), None);
        assert_eq!(
            call("use_tool", json!({ "tool_name": "kernel__run_code" })),
            None
        );
        assert!(call("use_tool", json!({ "tool_name": "mail__send" })).is_some());
        assert!(call("use_tool", json!({ "tool_name": "kernels__run" })).is_some());
        assert!(call("run_terminal_command", json!({ "command": "ls" })).is_some());
        let servers = |names: Value| strayed("_x.ai/mcp/servers_updated", &names);
        assert_eq!(servers(json!({ "mcpServers": [] })), None);
        assert_eq!(
            servers(json!({ "mcpServers": [{ "name": "kernel" }] })),
            None
        );
        let other = servers(json!({ "mcpServers": [{ "name": "kernel" }, { "name": "mail" }] }));
        assert!(other.unwrap().contains("mail"));
    }

    /// Grok sometimes asks for the list of its tools through the other of the two: it runs
    /// nothing. No other name without a server is let through by it, one of its own tools least.
    #[test]
    fn the_list_asked_for_through_use_tool_does_not_end_the_session() {
        let through = |name: &str| {
            let update = json!({ "sessionUpdate": "tool_call", "toolCallId": "t",
                "rawInput": { "tool_name": name, "tool_input": { "query": "run" } },
                "_meta": { "x.ai/tool": { "name": "use_tool" } } });
            strayed("session/update", &json!({ "update": update }))
        };
        assert_eq!(through("search_tool"), None);
        for own in [
            "use_tool",
            "run_terminal_command",
            "read_file",
            "web_search",
            "search_tools",
            "search_tool__run",
            "",
        ] {
            assert!(through(own).is_some(), "{own}");
        }
    }

    /// On, it would bring what one session read into every later one.
    #[test]
    fn grok_starts_without_its_memory() {
        let dir = tempfile::tempdir().unwrap();
        let env = env(dir.path()).unwrap();
        assert!(env.contains(&("GROK_MEMORY".into(), "0".into())));
    }

    #[test]
    fn an_empty_login_is_none() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(login_file(dir.path()), None);
        std::fs::write(dir.path().join("auth.json"), "{}\n").unwrap();
        assert_eq!(login_file(dir.path()), None);
        std::fs::write(dir.path().join("auth.json"), "{\"never\":\"read\"}").unwrap();
        assert!(login_file(dir.path()).is_some());
    }
}
