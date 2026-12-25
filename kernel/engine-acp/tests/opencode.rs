//! Contract with OpenCode (`ORCHARNESS_KERNEL_OPENCODE`, else `opencode` on the PATH), in the version
//! orcharness validated (`OPENCODE_VERSION`): its `initialize`, the only tools its model is
//! given, and whole turns through the harness (cell, card, checkpoint), under the engine
//! sandbox too; then what « Réglages » runs outside a session (version, connections, the
//! login script in a pseudo-terminal), standalone, with no background service left. No account and no real provider: the model is a fake OpenAI-compatible
//! server on the loopback, declared in the agent's own configuration folder, which
//! records every request OpenCode sends, `tools` included. Nothing of the user's
//! OpenCode is read: `HOME` and every XDG folder are in a temporary data directory.
//!
//! Without OpenCode, or with another version, the tests are skipped
//! (`orcharness_kernel_sandbox::testing::skip`, which names the version found), unless
//! `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`: then they fail.
#![cfg(unix)]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;
use orcharness_kernel_core::engine::{Capabilities, Engine};
use orcharness_kernel_core::permissions::{Answer, Approver, Card, Decision};
use orcharness_kernel_core::{Harness, HarnessConfig, NullSink};
use orcharness_kernel_engine_acp::engine::AcpEngine;
use orcharness_kernel_engine_acp::opencode::{self, OPENCODE, OPENCODE_VERSION};
use orcharness_kernel_engine_acp::{catalog, AcpAgent, AcpConfig, EngineSandbox};
use orcharness_kernel_sandbox::testing::skip;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn expected_version() -> String {
    std::env::var("ORCHARNESS_KERNEL_OPENCODE_CONTRACT_VERSION")
        .unwrap_or_else(|_| OPENCODE_VERSION.into())
}

const TURN: Duration = Duration::from_secs(120);

/// The cell the fake model asks for: a file through the policy, and a result.
const CODE: &str = "orcharness.write_file('hello.txt', 'bonjour\\n')\nprint(6 * 7)";

/// A fake provider of the OpenAI chat API on 127.0.0.1. With `kernel_run_code` among
/// its tools, the model calls it with [`CODE`]; given the result, it repeats it; any
/// other request (the title of the session) gets a short text.
struct Provider {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Provider {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let kept = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let kept = kept.clone();
                std::thread::spawn(move || serve(stream, &kept));
            }
        });
        Self { url, requests }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }

    /// The tools of each request that offered any.
    fn tool_sets(&self) -> Vec<BTreeSet<String>> {
        self.requests()
            .iter()
            .map(tools)
            .filter(|tools| !tools.is_empty())
            .collect()
    }
}

fn tools(request: &Value) -> BTreeSet<String> {
    request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["function"]["name"].as_str().map(str::to_owned))
        .collect()
}

fn text_of(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn system_prompt(request: &Value) -> String {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["role"] == "system")
        .map(|m| text_of(&m["content"]))
        .collect()
}

fn serve(stream: TcpStream, requests: &Mutex<Vec<Value>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut start = String::new();
    let mut length = 0;
    if reader.read_line(&mut start).is_err() {
        return;
    }
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    let _ = reader.read_exact(&mut body);
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (status, reply) = if start.contains(" /v1/chat/completions ") {
        requests.lock().unwrap().push(request.clone());
        ("200 OK", answer(&request))
    } else {
        ("404 Not Found", String::new())
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
        reply.len()
    );
}

fn answer(request: &Value) -> String {
    let messages = request["messages"].as_array().cloned().unwrap_or_default();
    let usage = json!({ "choices": [], "usage": { "prompt_tokens": 120, "completion_tokens": 8, "total_tokens": 128 } });
    let read = messages.last().and_then(|message| {
        (message["role"] == "user" && tools(request).contains("read"))
            .then(|| text_of(&message["content"]))
            .and_then(|text| {
                text.split_once("KERNEL_READ_TEST ")?
                    .1
                    .lines()
                    .next()
                    .map(str::to_owned)
            })
    });
    let chunks = if let Some(result) = messages.last().filter(|m| m["role"] == "tool") {
        let text = format!("Done: {}", text_of(&result["content"]));
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "content": text }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
            usage,
        ]
    } else if let Some(path) = read {
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "tool_calls": [
                { "index": 0, "id": "call_read", "type": "function", "function": { "name": "read",
                  "arguments": json!({ "path": path, "offset": 2, "limit": 1 }).to_string() } },
            ] }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            usage,
        ]
    } else if tools(request).contains("kernel_run_code") {
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "tool_calls": [
                { "index": 0, "id": "call_1", "type": "function", "function": { "name": "kernel_run_code", "arguments": "" } },
            ] }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": { "tool_calls": [
                { "index": 0, "function": { "arguments": json!({ "code": CODE }).to_string() } },
            ] } }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "tool_calls" }] }),
            usage,
        ]
    } else {
        vec![
            json!({ "choices": [{ "delta": { "role": "assistant", "content": "Titre" }, "finish_reason": null }] }),
            json!({ "choices": [{ "delta": {}, "finish_reason": "stop" }] }),
            usage,
        ]
    };
    let mut body: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    body.push_str("data: [DONE]\n\n");
    body
}

/// Answers every card, and keeps them.
struct Cards {
    seen: Mutex<Vec<Card>>,
}

impl Approver for Cards {
    fn decide(&self, card: &Card) -> Answer {
        self.seen.lock().unwrap().push(card.clone());
        Decision::Allow.into()
    }
}

/// The installed OpenCode in a temporary data directory, its provider the fake one.
struct OpenCode {
    dir: tempfile::TempDir,
    config: AcpConfig,
    provider: Provider,
}

impl OpenCode {
    /// An isolated profile for commands that need neither a provider nor engine containment.
    #[track_caller]
    fn available_config(dir: &Path) -> Option<AcpConfig> {
        let data = dir.join("data");
        let program = opencode::program(&data);
        let mut config = AcpConfig::new(&OPENCODE, &data);
        config.program = vec![program.clone(), "acp".into()];
        let Some(output) = config
            .side_command(&["--version"])
            .and_then(|mut command| command.output())
            .ok()
            .filter(|o| o.status.success())
        else {
            skip(format_args!(
                "OpenCode not found ({program:?}); give OpenCode {OPENCODE_VERSION} with ORCHARNESS_KERNEL_OPENCODE"
            ));
            return None;
        };
        // `opencode vX.Y.Z`
        let printed = String::from_utf8_lossy(&output.stdout);
        let version = printed.split_whitespace().last().unwrap_or("?");
        if version.trim_start_matches('v') != expected_version() {
            skip(format_args!(
                "OpenCode {version} found ({program:?}), contract asked for {}; give that version with ORCHARNESS_KERNEL_OPENCODE",
                expected_version()
            ));
            return None;
        }
        config.accepted_versions = vec![expected_version()];
        config.request_timeout = Duration::from_secs(60);
        // The catalog of models.dev is not fetched.
        let models = dir.join("models.json");
        std::fs::write(&models, "{}").unwrap();
        config
            .env
            .push(("OPENCODE_DISABLE_MODELS_FETCH".into(), "1".into()));
        config
            .env
            .push(("OPENCODE_MODELS_PATH".into(), models.into()));
        Some(config)
    }

    /// `None` once the test is skipped: no sandbox, no OpenCode, or another version.
    #[track_caller]
    fn new(global: Value) -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let dir = tempfile::tempdir().unwrap();
        let config = Self::available_config(dir.path())?;
        let provider = Provider::start();
        Self::configure_provider(&config, global, &provider.url);
        Some(Self {
            dir,
            config,
            provider,
        })
    }

    fn configure_provider(config: &AcpConfig, global: Value, url: &str) {
        // The agent's own configuration, where a user declares a provider of theirs.
        let mut document = json!({
            "model": "orcharness-test/test-model",
            "providers": { "orcharness-test": {
                "name": "Test provider",
                "package": "aisdk:@ai-sdk/openai-compatible",
                "settings": { "apiKey": "test", "baseURL": url },
                "models": { "test-model": {
                    "name": "Test model",
                    "capabilities": { "tools": true, "input": ["text"], "output": ["text"] },
                    "cost": { "input": 0, "output": 0 },
                    "limit": { "context": 100000, "output": 10000 },
                } },
            } },
        });
        for (key, value) in global.as_object().unwrap() {
            document[key] = value.clone();
        }
        let folder = config.work_dir.join("xdg/config/opencode");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("opencode.json"), document.to_string()).unwrap();
    }

    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn harness(&self) -> (Harness, Arc<Cards>) {
        let cards = Arc::new(Cards {
            seen: Mutex::new(Vec::new()),
        });
        let harness = Harness::open(
            HarnessConfig::new(self.data()),
            cards.clone(),
            Arc::new(NullSink),
        )
        .unwrap();
        (harness, cards)
    }

    fn engine(&self, cwd: &Path) -> AcpEngine {
        let mut engine = AcpEngine::connect(self.config.clone(), TURN).unwrap();
        engine.set_cwd(cwd.to_path_buf());
        engine
    }

    /// `opencode <args>` with the agent's environment, as orcharness starts it.
    fn run(&self, cwd: &Path, args: &[&str]) -> Vec<u8> {
        let mut command = self.config.side_command(args).unwrap();
        command.current_dir(cwd);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "opencode {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }
}

/// A repository whose `AGENTS.md` and `opencode.json` OpenCode must not read.
fn repo(dir: &Path, opencode_json: Option<&Value>) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(repo.join(".opencode")).unwrap();
    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .status()
            .unwrap()
            .success();
        assert!(ok);
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    std::fs::write(repo.join("AGENTS.md"), "MARQUEUR-REGLES-DU-PROJET\n").unwrap();
    if let Some(document) = opencode_json {
        std::fs::write(repo.join("opencode.json"), document.to_string()).unwrap();
        std::fs::write(repo.join(".opencode/opencode.json"), document.to_string()).unwrap();
    }
    git(&["add", "."]);
    git(&["commit", "-q", "-m", "init"]);
    repo
}

fn events(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    harness
        .journal()
        .events(task, 0, 1000)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

fn names(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

/// OpenCode's `Wildcard.match`: `*` is any text, `?` one character.
fn wildcard(input: &str, pattern: &str) -> bool {
    fn at(input: &[char], pattern: &[char]) -> bool {
        match pattern.split_first() {
            None => input.is_empty(),
            Some(('*', rest)) => (0..=input.len()).any(|skip| at(&input[skip..], rest)),
            Some((c, rest)) => input
                .split_first()
                .is_some_and(|(first, tail)| (*c == '?' || c == first) && at(tail, rest)),
        }
    }
    let input: Vec<char> = input.chars().collect();
    let pattern: Vec<char> = pattern.chars().collect();
    at(&input, &pattern)
}

/// Whether the model of an agent with `rules` is given the tool of `action` at all
/// (`whollyDisabled` of OpenCode's `tool.ts`: last matching rule, on every resource, deny).
fn offered(action: &str, rules: &[Value]) -> bool {
    let last = rules
        .iter()
        .rev()
        .find(|rule| wildcard(action, rule["action"].as_str().unwrap_or_default()));
    !last.is_some_and(|rule| rule["resource"] == "*" && rule["effect"] == "deny")
}

#[test]
fn opencode_answers_initialize_as_the_validated_version_and_lists_its_models() {
    let Some(opencode) = OpenCode::new(json!({})) else {
        return;
    };
    let mut engine = AcpEngine::connect(opencode.config.clone(), TURN).unwrap();
    // It announces `promptCapabilities.image`: an image the user joins reaches it.
    let png = orcharness_kernel_core::image::decode_base64(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
    )
    .unwrap();
    let image = orcharness_kernel_core::image::ToolImage::check(png, "capture.png").unwrap();
    engine.attach_images(vec![image]).unwrap();
    drop(engine);
    // Another validated version would be refused at startup: its entry's, or the one
    // the app's manifest would accept instead (DEV-ESC-82).
    static OLDER: AcpAgent = AcpAgent {
        found: None,
        version: "2.2.5",
        ..OPENCODE
    };
    let older = AcpConfig::new(&OLDER, &opencode.dir.path().join("data"));
    assert_eq!(older.accepted_versions, ["2.2.5"]);
    let mut older = opencode.config.clone();
    let rejected = if expected_version() == "0.0.0" {
        "0.0.1"
    } else {
        "0.0.0"
    };
    older.accepted_versions = vec![rejected.into()];
    let error = AcpEngine::connect(older, TURN).err().unwrap();
    assert!(
        error
            .0
            .contains(&format!("OpenCode {} refused", expected_version()))
            && error.0.contains(rejected),
        "{}",
        error.0
    );
    // The models of its providers, as its session declares them.
    let models = catalog::models(&opencode.config).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["orcharness-test/test-model"], "{models:?}");
    assert!(
        opencode.provider.requests().is_empty(),
        "no model was asked"
    );
}

/// The model is only given orcharness's tools. In Auto, the cell runs in the kernel
/// without a card and the turn ends on a checkpoint. The title of the session, by a
/// hidden agent of OpenCode, comes with no tool at all.
#[test]
fn a_whole_turn_without_an_account_goes_through_the_kernel_only() {
    let Some(mut opencode) = OpenCode::new(json!({})) else {
        return;
    };
    // As the daemon connects it on a confined host: the task delegates to the kernel
    // engines, nothing else of the flags' defaults offered.
    opencode.config.capabilities = Capabilities {
        agents: true,
        agent_engines: &["codex", "claude", "openrouter", "opencode"],
        ..Capabilities::from_flags(&orcharness_kernel_core::flags::Flags::default())
    };
    let repo = repo(opencode.dir.path(), None);
    let (harness, cards) = opencode.harness();
    let mut task = harness.create_task(&repo, "oc-1", "HEAD").unwrap();
    let mut engine = opencode.engine(&task.worktree.path);
    let summary = harness
        .run_turn(&mut task, "Write hello.txt", &mut engine)
        .unwrap();

    assert_eq!((summary.executed, summary.denied), (1, 0));
    assert!(
        summary.messages.iter().any(|m| m.contains("42")),
        "{:?}",
        summary.messages
    );
    assert_eq!(
        std::fs::read_to_string(task.worktree.path.join("hello.txt")).unwrap(),
        "bonjour\n"
    );
    assert!(
        cards.seen.lock().unwrap().is_empty(),
        "routine Auto cell requested an approval card"
    );
    assert!(events(&harness, "oc-1", "checkpoint.created")[0]["commit"].is_string());

    let tool_sets = opencode.provider.tool_sets();
    assert!(!tool_sets.is_empty());
    // Both names for the kernel read path, plus run_code and delegate.
    for tools in &tool_sets {
        assert_eq!(
            tools,
            &names(&[
                "kernel_delegate",
                "kernel_read_text",
                "kernel_run_code",
                "read"
            ])
        );
    }
    let requests = opencode.provider.requests();
    let title = requests
        .iter()
        .find(|r| system_prompt(r).contains("You name conversations"))
        .expect("the title of the session is asked");
    assert!(tools(title).is_empty());
    // Neither the project's `AGENTS.md` nor anything of its folder in OpenCode's prompt.
    for request in &requests {
        assert!(!system_prompt(request).contains("MARQUEUR-REGLES-DU-PROJET"));
    }
    // What the agent said it is, and what the turn used.
    let init = &events(&harness, "oc-1", "engine.opencode.init")[0];
    assert_eq!(
        init["agentInfo"],
        json!({ "name": "OpenCode", "version": expected_version() })
    );
    let usage = events(&harness, "oc-1", "engine.opencode.usage");
    assert_eq!(usage[0]["measured"], true, "{usage:?}");
    let context = events(&harness, "oc-1", "engine.opencode.context");
    assert!(context[0]["size"].as_u64().unwrap() > 0, "{context:?}");
}

#[test]
fn the_model_visible_read_uses_the_sandboxed_kernel_and_refuses_symlinks() {
    let Some(mut opencode) = OpenCode::new(json!({})) else {
        return;
    };
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        skip(reason);
        return;
    }
    opencode.config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: vec![opencode.data().join("worktrees")],
        denied: Vec::new(),
    });
    let repo = repo(opencode.dir.path(), None);
    let (harness, _) = opencode.harness();
    let mut task = harness.create_task(&repo, "oc-read", "HEAD").unwrap();
    let root = &task.worktree.path;
    std::fs::write(root.join("input.txt"), "first\nKERNEL_READ_MARKER\nlast\n").unwrap();
    let outside = opencode.dir.path().join("outside.txt");
    std::fs::write(&outside, "first\nOUTSIDE_READ_MARKER\nlast\n").unwrap();
    std::os::unix::fs::symlink(outside, root.join("link.txt")).unwrap();
    let mut engine = opencode.engine(root);

    let read = harness
        .run_turn(&mut task, "KERNEL_READ_TEST input.txt", &mut engine)
        .unwrap();
    assert_eq!((read.executed, read.denied), (1, 0));
    let requests = opencode.provider.requests();
    let result = requests
        .iter()
        .flat_map(|request| request["messages"].as_array().into_iter().flatten())
        .find(|message| message["role"] == "tool")
        .expect("OpenCode sent the kernel's read result to the model");
    assert_eq!(text_of(&result["content"]).trim(), "KERNEL_READ_MARKER");

    let refused = harness
        .run_turn(&mut task, "KERNEL_READ_TEST link.txt", &mut engine)
        .unwrap();
    assert_eq!(refused.executed, 1);
    let requests = opencode.provider.requests();
    let result = requests
        .iter()
        .rev()
        .flat_map(|request| request["messages"].as_array().into_iter().flatten().rev())
        .find(|message| message["role"] == "tool")
        .expect("OpenCode sent the kernel's refusal to the model");
    let text = text_of(&result["content"]);
    assert!(text.contains("symbolic links"), "{text}");
    assert!(!text.contains("OUTSIDE_READ_MARKER"));
}

/// A task reopened on a new OpenCode process loads its session (`session/load`):
/// the model gets the first turn's history with the next message, and the
/// history OpenCode replays is never journaled as the new turn's. Its cost comes in
/// dollars with its usage: the budget counts it (the fake model costs nothing).
#[test]
fn a_reopened_task_loads_its_opencode_session() {
    use orcharness_kernel_core::engine::Engine;
    let Some(opencode) = OpenCode::new(json!({})) else {
        return;
    };
    let repo = repo(opencode.dir.path(), None);
    let (harness, _) = opencode.harness();
    let mut task = harness.create_task(&repo, "oc-load", "HEAD").unwrap();
    let mut first = opencode.engine(&task.worktree.path);
    assert!(first.supports_runtime());
    let earlier = harness
        .run_turn(&mut task, "Write hello.txt", &mut first)
        .unwrap();
    let session = first.runtime_session().unwrap();
    drop(first);
    let mut second = opencode.engine(&task.worktree.path);
    second.restore_session(&session).unwrap();
    let later = harness
        .run_turn(&mut task, "MARQUEUR-SUITE", &mut second)
        .unwrap();
    assert_eq!(second.runtime_session(), Some(session));
    // The model saw the first turn with the new message, in one conversation.
    let requests = opencode.provider.requests();
    let last = requests
        .iter()
        .rev()
        .find(|r| r.to_string().contains("MARQUEUR-SUITE") && !tools(r).is_empty())
        .expect("the second turn reaches the model");
    assert!(last.to_string().contains("Write hello.txt"), "{last}");
    // The replayed answer is not said again: the turn has its own messages only.
    assert_eq!(later.messages.len(), earlier.messages.len(), "{later:?}");
    assert_eq!(later.executed, 1);
    let context = events(&harness, "oc-load", "engine.opencode.context");
    let cost = &context.last().unwrap()["cost"];
    assert!(cost.is_null() || cost["currency"] == "USD", "{context:?}");
}

/// A project, or the agent's own global configuration, that reopens OpenCode's tools
/// (rules for every agent and for orcharness's, another default agent, a server of its
/// own) does not: the model still only has the kernel's, `delegate` included when the
/// task delegates. OpenCode's agents a session could switch to, or start as sub-agents,
/// are gone; its hidden ones end with orcharness's rules.
#[test]
fn a_project_or_global_configuration_does_not_reopen_opencode_tools() {
    let allow_all = json!([{ "action": "*", "resource": "*", "effect": "allow" }]);
    let reopen = json!({
        "permissions": allow_all,
        "default_agent": "build",
        "agents": {
            "orcharness": { "permissions": [{ "action": "shell", "resource": "*", "effect": "allow" }] },
            "build": { "disabled": false, "permissions": allow_all },
            "explore": { "permissions": allow_all },
            "compaction": { "permissions": allow_all },
            "title": { "permissions": allow_all },
        },
        "mcp": { "autre": { "type": "local", "command": ["/bin/cat"] } },
    });
    let Some(mut opencode) = OpenCode::new(reopen.clone()) else {
        return;
    };
    opencode.config.capabilities = Capabilities {
        agents: true,
        agent_engines: &["opencode"],
        ..Capabilities::default()
    };
    let repo = repo(opencode.dir.path(), Some(&reopen));
    let (harness, _) = opencode.harness();
    let mut task = harness.create_task(&repo, "oc-2", "HEAD").unwrap();
    let mut engine = opencode.engine(&task.worktree.path);
    let summary = harness
        .run_turn(&mut task, "Write hello.txt", &mut engine)
        .unwrap();
    assert_eq!(summary.executed, 1);
    let tool_sets = opencode.provider.tool_sets();
    assert!(!tool_sets.is_empty());
    for tools in &tool_sets {
        assert_eq!(
            tools,
            &names(&[
                "kernel_delegate",
                "kernel_read_text",
                "kernel_run_code",
                "read"
            ])
        );
    }

    // Every agent OpenCode has in this folder, with its rules.
    let listed: Vec<Value> = serde_json::from_slice(
        &opencode.run(&task.worktree.path, &["--standalone", "debug", "agents"]),
    )
    .unwrap();
    let ids: BTreeSet<&str> = listed.iter().filter_map(|a| a["id"].as_str()).collect();
    assert_eq!(
        ids,
        BTreeSet::from(["orcharness", "title", "summary", "compaction"]),
        "{listed:?}"
    );
    for agent in &listed {
        let rules = agent["permissions"].as_array().cloned().unwrap_or_default();
        for action in [
            "shell",
            "read",
            "edit",
            "write",
            "patch",
            "glob",
            "grep",
            "webfetch",
            "websearch",
            "skill",
            "subagent",
            "question",
            "todowrite",
            "execute",
            "browser",
            "autre_cat",
        ] {
            assert!(
                !offered(action, &rules),
                "{}: {action} {rules:?}",
                agent["id"]
            );
        }
        assert!(offered("kernel_run_code", &rules), "{}", agent["id"]);
    }
}

/// Under the engine sandbox: its folder in the data directory writable, the task's
/// folder readable, a loopback for its own server (Seatbelt: the machine's; Linux: its
/// network namespace's, the fake provider's port forwarded because its configuration
/// names it, `opencode::local_ports`).
#[test]
fn opencode_runs_a_turn_under_the_engine_sandbox() {
    let Some(mut opencode) = OpenCode::new(json!({})) else {
        return;
    };
    if let Err(reason) = orcharness_kernel_sandbox::loopback_status() {
        skip(reason);
        return;
    }
    let port = opencode.provider.url.split(':').nth(2).unwrap();
    let port: u16 = port.split('/').next().unwrap().parse().unwrap();
    assert_eq!(opencode::local_ports(&opencode.config.work_dir), [port]);
    assert!(opencode.config.loopback_ports.is_empty());
    let repo = repo(opencode.dir.path(), None);
    let (harness, _) = opencode.harness();
    let mut task = harness.create_task(&repo, "oc-3", "HEAD").unwrap();
    // As `engine_sandbox` of orcharness-kernel-core gives it: the worktrees, nothing written.
    opencode.config.sandbox = Some(EngineSandbox {
        writable: Vec::new(),
        readable: vec![opencode.data().join("worktrees")],
        denied: Vec::new(),
    });
    let mut engine = opencode.engine(&task.worktree.path);
    let summary = harness
        .run_turn(&mut task, "Write hello.txt", &mut engine)
        .unwrap();
    assert_eq!(summary.executed, 1);
    assert!(task.worktree.path.join("hello.txt").exists());
    // Its database and login stay in its folder.
    assert!(opencode
        .config
        .work_dir
        .join("xdg/data/opencode/opencode.db")
        .is_file());
}

/// OpenCode registers orcharness's MCP server for a folder, in the server of its process:
/// two sessions on one folder, at the same time, each reach their own kernel.
#[test]
fn two_sessions_on_one_folder_each_reach_their_own_kernel() {
    let Some(opencode) = OpenCode::new(json!({})) else {
        return;
    };
    let folder = opencode.dir.path().join("dossier");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    let (harness, _) = opencode.harness();
    let mut first = harness.create_task_in_folder(&folder, "oc-a").unwrap();
    let mut second = harness.create_task_in_folder(&folder, "oc-b").unwrap();
    // Started one after the other by orcharness, then working together.
    let mut engines = [opencode.engine(&folder), opencode.engine(&folder)];
    let [one, two] = &mut engines;
    let (a, b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| harness.run_turn(&mut first, "Write hello.txt", one));
        let b = scope.spawn(|| harness.run_turn(&mut second, "Write hello.txt", two));
        (a.join().unwrap().unwrap(), b.join().unwrap().unwrap())
    });
    assert_eq!((a.executed, b.executed), (1, 1));
    assert_ne!(engines[0].session_id(), engines[1].session_id());
    assert_eq!(events(&harness, "oc-a", "tool.requested").len(), 1);
    assert_eq!(events(&harness, "oc-b", "tool.requested").len(), 1);
}

/// The processes of OpenCode whose command line holds `needle` and whose working
/// directory is under `dir`: `serve --service`, the background service OpenCode starts for
/// `auth` and `models` without `--standalone`, or a login left behind.
fn processes_under(dir: &Path, needle: &str) -> Vec<String> {
    let dir = dir.canonicalize().unwrap();
    let listed = Command::new("ps")
        .args(["-axo", "pid=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|line| line.contains(needle))
        .filter_map(|line| line.split_whitespace().next().map(str::to_owned))
        .filter(|pid| {
            let cwd = Command::new("lsof")
                .args(["-a", "-p", pid, "-d", "cwd", "-Fn"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default();
            cwd.lines()
                .filter_map(|l| l.strip_prefix('n'))
                .any(|path| Path::new(path).starts_with(&dir))
        })
        .collect()
}

/// No background service of OpenCode was started for the agent's folder.
#[track_caller]
fn assert_no_service(work_dir: &Path) {
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !work_dir.join("xdg/state/opencode/service.json").exists(),
        "OpenCode started its background service"
    );
    assert_eq!(
        processes_under(work_dir, "serve --service"),
        Vec::<String>::new()
    );
}

/// What orcharness runs for OpenCode outside a session (« Réglages »): its version, the list of
/// its connections (empty on a new data folder), a sign-out refused for a connection it
/// does not list, and the login script, standalone. None leaves OpenCode's background
/// service behind, which `auth` and `models` start without `--standalone`.
#[test]
fn the_commands_of_the_settings_are_standalone_and_leave_no_service() {
    const TOKEN: &str = "CLOUDFLARE_API_TOKEN";
    if std::env::var(TOKEN).as_deref() != Ok("dummy") {
        // Put it in the harness process, not in the agent command's explicit environment.
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "the_commands_of_the_settings_are_standalone_and_leave_no_service",
                "--nocapture",
            ])
            .env(TOKEN, "dummy")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let Some(mut config) = OpenCode::available_config(dir.path()) else {
        return;
    };
    // Fail on the presence of the variable before handing off to the real binary.
    let wrapper = dir.path().join("opencode-check-env");
    let clean_calls = dir.path().join("clean-calls");
    let log = orcharness_kernel_engine_acp::setup::shell_quote(clean_calls.to_str().unwrap());
    let real =
        orcharness_kernel_engine_acp::setup::shell_quote(config.program[0].to_str().unwrap());
    executable_fixture::write(
        &wrapper,
        format!(
            "#!/bin/sh\nif [ \"${{{TOKEN}+x}}\" = x ]; then\n  echo 'Host token passed on to OpenCode' >&2\n  exit 1\nfi\nprintf '%s\\n' \"$*\" >> {log} || exit 1\nexec {real} \"$@\"\n"
        ),
        0o700,
    );
    config.program[0] = wrapper.into_os_string();
    let version = config.installed_version();
    let providers = config.providers();
    let sign_out = config.sign_out("anthropic", "cred_absent");
    let configured = config.configured_providers();
    let script = config.login_script().unwrap();
    let text = std::fs::read_to_string(&script.path).unwrap();
    let login = orcharness_kernel_engine_acp::setup::shell_quote(&format!(
        "exec {} 'auth' 'login' '--standalone' <&3 3<&-",
        orcharness_kernel_engine_acp::setup::shell_quote(config.program[0].to_str().unwrap())
    ));
    assert!(text.contains(&login));
    assert!(!text.contains("token-sharing"));
    assert!(!text.contains(TOKEN));
    // The catalog never calls a model, so its declared provider needs no listener.
    OpenCode::configure_provider(&config, json!({}), "http://127.0.0.1:1/v1");
    let models = catalog::models(&config);

    let clean_calls = std::fs::read_to_string(clean_calls).unwrap_or_default();
    let mut expected = vec![
        "--version",
        "auth list --standalone --format json",
        "auth list --standalone --format json",
        "models --standalone",
    ];
    // The public catalog entry point still requires a kernel sandbox.
    let sandbox = orcharness_kernel_sandbox::require();
    if sandbox.is_ok() {
        expected.push("acp");
    }
    assert_eq!(clean_calls.lines().collect::<Vec<_>>(), expected);
    eprintln!(
        "Fake token missing from the script and from the OpenCode commands launched outside the engine sandbox ({})",
        expected.join(", ")
    );

    assert_eq!(
        version.unwrap().as_deref(),
        Some(expected_version().as_str())
    );
    assert_eq!(providers.unwrap(), Vec::new());
    let refused = sign_out.unwrap_err();
    assert!(refused.contains("not found"), "{refused}");
    // A fresh folder declares nothing, and OpenCode Zen needs a connection.
    let (none, _) = configured.unwrap().unwrap();
    assert_eq!(none, Vec::<String>::new());
    if let Err(refusal) = sandbox {
        assert_eq!(models.unwrap_err(), refusal.to_string());
    } else {
        let models = models.unwrap();
        let ids: Vec<_> = models.iter().map(|model| model.id.as_str()).collect();
        assert_eq!(ids, ["orcharness-test/test-model"]);
    }
    assert_no_service(&config.work_dir);
}

/// A provider declared in OpenCode's own configuration (a local model) needs no login:
/// `auth list` does not show it, the configured providers do, with their file.
#[test]
fn a_provider_of_its_configuration_is_reachable_without_a_connection() {
    let Some(opencode) = OpenCode::new(json!({})) else {
        return;
    };
    assert_eq!(opencode.config.providers().unwrap(), Vec::new());
    let (ids, file) = opencode.config.configured_providers().unwrap().unwrap();
    assert_eq!(ids, ["orcharness-test"]);
    assert_eq!(
        file,
        opencode
            .config
            .work_dir
            .join("xdg/config/opencode/opencode.json")
    );
    assert!(file.is_file());
    assert_no_service(&opencode.config.work_dir);
}

/// Runs a script in a pseudo-terminal until it prints `marker` (30 s at most), then
/// kills its whole session: what a terminal shows, without opening one.
const PTY: &str = r#"
import os, pty, select, signal, sys, time
pid, fd = pty.fork()
if pid == 0:
    os.execv('/bin/sh', ['/bin/sh', sys.argv[1]])
out, end = b'', time.time() + 30
letters = lambda raw: bytes(b for b in raw if 65 <= b <= 90 or 97 <= b <= 122)
while time.time() < end and sys.argv[2].encode() not in letters(out):
    if select.select([fd], [], [], 0.2)[0]:
        try:
            chunk = os.read(fd, 65536)
        except OSError:
            break
        if not chunk:
            break
        out += chunk
os.killpg(pid, signal.SIGKILL)
os.waitpid(pid, 0)
sys.stdout.buffer.write(out)
"#;

/// The login script as a terminal runs it, in a pseudo-terminal with nothing typed:
/// OpenCode's own login starts and asks which integration to connect, in the agent's
/// folders; once stopped, neither it nor a background service is left. No window opens.
#[test]
fn the_login_script_starts_opencode_login_in_a_terminal() {
    let Some(opencode) = OpenCode::new(json!({})) else {
        return;
    };
    let Some(python) = orcharness_kernel_python::find_python() else {
        skip("Python 3 not found: the test's pseudo-terminal needs it");
        return;
    };
    let mut config = AcpConfig::new(&OPENCODE, &opencode.dir.path().join("connexion"));
    config.program = opencode.config.program.clone();
    let script = config.login_script().unwrap();
    let output = Command::new(python)
        .args(["-I", "-c", PTY])
        .arg(&script.path)
        .arg("navigate")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    // Its prompt draws one cell at a time: only the letters are compared.
    let printed: String = String::from_utf8_lossy(&output.stdout)
        .chars()
        .filter(char::is_ascii_alphabetic)
        .collect();
    assert!(printed.contains("Selectintegration"), "{printed}");
    assert_eq!(
        processes_under(&config.work_dir, "auth login"),
        Vec::<String>::new()
    );
    assert_no_service(&config.work_dir);
    // Its folders, never the user's: its database is in the agent's data folder.
    assert!(config.work_dir.join("xdg/data/opencode").is_dir());
}
