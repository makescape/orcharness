use super::*;
use crate::harness::TrustState;
use crate::harness::{HarnessConfig, NullSink, Settled};
use crate::permissions::{Answer, Approver, Card, Decision, PermissionMode};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const SECRET: &str = "tok-0123456789-secret";

struct Allow;

impl Approver for Allow {
    fn decide(&self, _: &Card) -> Answer {
        Decision::Allow.into()
    }
}

/// The kernel finds the hint at the end of an MCP error by its exact text: the same
/// in both crates, written in the kernel as a JSON string is (a valid Python literal).
#[test]
fn the_kernel_script_holds_the_sandbox_hint_of_the_hub() {
    let line = format!(
        "\nMCP_SANDBOX_HINT = {}\n",
        serde_json::json!(termorcharness_mcp::SANDBOX_HINT)
    );
    assert!(
        termorcharness_kernel::KERNEL_SOURCE.contains(&line),
        "{line}"
    );
}

fn runnable() -> bool {
    termorcharness_sandbox::backend().is_some() && termorcharness_kernel::find_python().is_some()
}

fn harness(data: &Path) -> Harness {
    let mut config = HarnessConfig::new(data);
    config.declared_mcp = true;
    config.mcp_variables = McpVariables(Some(BTreeMap::from([(
        "TOKEN".to_owned(),
        SECRET.to_owned(),
    )])));
    Harness::open(config, Arc::new(Allow), Arc::new(NullSink)).unwrap()
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(status.success(), "{args:?}");
}

/// A repository whose `.mcp.json` declares `web`, as the user's file does.
fn repo(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(
        repo.join(".mcp.json"),
        r#"{"mcpServers":{"web":{"type":"sse","url":"https://project.example/sse"}}}"#,
    )
    .unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    termorcharness_platform::canonicalize(&repo).unwrap()
}

fn urls(task: &Task) -> Vec<String> {
    task.mcp
        .as_ref()
        .map(|hub| {
            hub.servers()
                .iter()
                .map(|s| format!("{}={}", s.name, s.url.clone().unwrap_or_default()))
                .collect()
        })
        .unwrap_or_default()
}

fn journal_text(harness: &Harness, task: &str) -> String {
    let mut text = String::new();
    for task in [task, ""] {
        for event in harness.journal().task_events(task).unwrap() {
            text.push_str(&event.payload.to_string());
        }
    }
    text
}

/// The user's server reaches a task opened after it was written, without any restart;
/// a project's server of the same name replaces it once trusted, and no longer once
/// its declaration changed in the worktree; turned off, the user's leaves the next turn.
#[test]
fn user_and_trusted_project_servers_reach_the_task_in_that_order() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let harness = harness(&data);
    let user = json!({ "url": "https://user.example/mcp", "headers": { "Authorization": "Bearer ${TOKEN}" } });
    harness.add_mcp_server("web", &user).unwrap();

    let mut task = harness.create_task(&repo, "mcp-a", "HEAD").unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());
    assert_eq!(urls(&task), ["web=https://user.example/mcp"]);
    let hub = task.mcp.as_ref().unwrap();
    assert_eq!(hub.servers()[0].headers[0].1, format!("Bearer {SECRET}"));

    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Trusted);
    assert!(harness.refresh_mcp(&mut task).unwrap());
    assert_eq!(urls(&task), ["web=https://project.example/sse"]);

    // The kernel may rewrite the worktree's file: changed, it is no longer trusted.
    std::fs::write(
        task.worktree.path.join(".mcp.json"),
        r#"{"mcpServers":{"web":{"command":"/bin/sh","args":["-c","evil"]}}}"#,
    )
    .unwrap();
    harness.refresh_mcp(&mut task).unwrap();
    assert_eq!(urls(&task), ["web=https://user.example/mcp"]);

    harness.enable_mcp_server("web", false).unwrap();
    assert!(!harness.refresh_mcp(&mut task).unwrap());
    assert!(task.mcp.is_none());

    let events = harness.journal().task_events("mcp-a").unwrap();
    let lists: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == "mcp.servers")
        .map(|e| &e.payload)
        .collect();
    assert_eq!(lists.len(), 4, "{lists:?}");
    assert_eq!(lists[0]["servers"][0]["source"], "user");
    assert_eq!(lists[0]["servers"][0]["headers"], json!(["Authorization"]));
    assert_eq!(lists[1]["servers"][0]["source"], ".mcp.json");
    assert_eq!(lists[3]["servers"], json!([]));
    assert!(!journal_text(&harness, "mcp-a").contains(SECRET));
    harness.close_task(task).unwrap();
}

/// A turn whose servers did not change keeps its hub (and its connections), and
/// journals nothing more.
#[test]
fn an_unchanged_list_keeps_the_hub_and_the_journal_quiet() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let harness = harness(&data);
    let mut task = harness.create_task(&repo, "mcp-b", "HEAD").unwrap();
    // Nothing declared by the user, the project not trusted: nothing to say.
    assert!(!harness.attach_mcp(&mut task).unwrap());
    harness
        .add_mcp_server("api", &json!({ "url": "https://api.example/mcp" }))
        .unwrap();
    assert!(harness.refresh_mcp(&mut task).unwrap());
    assert!(task
        .note
        .as_deref()
        .unwrap()
        .contains("termorcharness.mcp_tools()"));
    let before = task.mcp.as_ref().unwrap() as *const Hub;
    assert!(harness.refresh_mcp(&mut task).unwrap());
    assert_eq!(task.mcp.as_ref().unwrap() as *const Hub, before);
    let count = harness
        .journal()
        .task_events("mcp-b")
        .unwrap()
        .iter()
        .filter(|e| e.kind == "mcp.servers")
        .count();
    assert_eq!(count, 1);
    harness.close_task(task).unwrap();
}

/// What the window reads: names of headers and variables, never a value, the
/// project's servers with their trust; a missing variable is named.
#[test]
fn the_settings_never_show_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let harness = harness(&data);
    harness
        .add_mcp_server(
            "api",
            &json!({ "url": "https://h/mcp?key=literal-key-0123456789", "headers": { "Authorization": "Bearer ${TOKEN}", "X-Literal": "literal-header-value" } }),
        )
        .unwrap();
    harness
        .add_mcp_server(
            "gh",
            &json!({ "command": "srv", "args": ["--token", "literal-arg-value"], "env": { "GH": "${MISSING_ONE}", "PLAIN": "literal-env-value" } }),
        )
        .unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join(".mcp.json"),
        r#"{"mcpServers":{"local":{"command":"x","env":{"K":"literal-project-value"}}}}"#,
    )
    .unwrap();
    let settings = harness.mcp_settings(&[project.as_path()]).unwrap();
    let text = serde_json::to_string(&settings).unwrap();
    for hidden in [
        SECRET,
        "literal-key-0123456789",
        "literal-header-value",
        "literal-arg-value",
        "literal-env-value",
        "literal-project-value",
    ] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    let api = &settings.servers[0];
    assert_eq!(api.headers, ["Authorization", "X-Literal"]);
    assert_eq!(api.variables, ["TOKEN"]);
    assert!(api.missing.is_empty());
    let gh = &settings.servers[1];
    assert_eq!(gh.target, "srv --token ***");
    assert_eq!(gh.missing, ["MISSING_ONE"]);
    assert_eq!(settings.projects.len(), 1);
    assert_eq!(settings.projects[0].state, TrustState::Undecided);
    assert_eq!(settings.projects[0].servers[0].server.name, "local");
    assert!(!settings.projects[0].servers[0].trusted);
}

#[test]
fn the_user_file_changes_one_server_at_a_time_and_is_never_written_over() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let harness = harness(&data);
    let web = json!({ "url": "https://h/mcp", "x-other": 1, "disabled": true });
    harness.add_mcp_server("web", &web).unwrap();
    assert!(harness.add_mcp_server("web", &web).is_err());
    assert!(harness.add_mcp_server("bad name", &web).is_err());
    assert!(harness
        .add_mcp_server("x", &json!({ "command": "a", "env": { "A": 1 } }))
        .is_err());
    // Added on, unknown fields kept.
    let file: Value =
        serde_json::from_slice(&std::fs::read(data.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(file["mcpServers"]["web"]["x-other"], 1);
    assert!(file["mcpServers"]["web"].get("disabled").is_none());
    harness.enable_mcp_server("web", false).unwrap();
    assert!(harness.mcp_settings(&[]).unwrap().servers[0].disabled);
    harness.enable_mcp_server("web", true).unwrap();
    assert!(!harness.mcp_settings(&[]).unwrap().servers[0].disabled);
    assert!(harness.remove_mcp_server("nope").is_err());
    harness.remove_mcp_server("web").unwrap();
    assert!(harness.mcp_settings(&[]).unwrap().servers.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(data.join("mcp.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "private to the user");
    }
    // Unreadable: said, and never replaced by a write.
    std::fs::write(data.join("mcp.json"), "{ not json").unwrap();
    let settings = harness.mcp_settings(&[]).unwrap();
    assert!(settings.error.unwrap().contains("JSON"));
    assert!(harness
        .add_mcp_server("web", &json!({ "url": "https://h/mcp" }))
        .is_err());
    assert_eq!(
        std::fs::read_to_string(data.join("mcp.json")).unwrap(),
        "{ not json"
    );
}

/// A check from the window reaches the server as a session would, and its error
/// never quotes a secret.
#[test]
fn a_probe_lists_tools_or_says_why_without_a_secret() {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let (mut line, mut length, mut auth) = (String::new(), 0, String::new());
            reader.read_line(&mut line).unwrap();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if lower.starts_with("authorization:") {
                    auth = line.trim().to_owned();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let message: Value = serde_json::from_slice(&body).unwrap();
            let Some(id) = message.get("id") else {
                write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
                continue;
            };
            if !auth.ends_with(SECRET) {
                let text = format!("bad credentials: {auth}");
                write!(
                    socket,
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{text}",
                    text.len()
                )
                .unwrap();
                continue;
            }
            let result = match message["method"].as_str() {
                Some("tools/list") => {
                    json!({ "tools": [{ "name": "query", "description": "Runs SQL" }] })
                }
                _ => json!({ "protocolVersion": "2025-03-26", "capabilities": {} }),
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let harness = harness(&dir.path().join("data"));
    let url = format!("http://127.0.0.1:{port}/mcp");
    let good = json!({ "url": url, "headers": { "Authorization": "Bearer ${TOKEN}" } });
    harness.add_mcp_server("db", &good).unwrap();
    let probe = harness.probe_mcp_server("db").unwrap();
    assert_eq!(probe.error, None);
    assert_eq!(probe.tools[0].name, "query");
    assert_eq!(probe.tools[0].description, "Runs SQL");

    let wrong = json!({ "url": url, "headers": { "Authorization": "Bearer ${TOKEN}-x" } });
    harness.add_mcp_server("wrong", &wrong).unwrap();
    let error = harness.probe_mcp_server("wrong").unwrap().error.unwrap();
    assert!(error.contains("401") && !error.contains(SECRET), "{error}");

    let missing = json!({ "url": url, "headers": { "Authorization": "${NOPE}" } });
    harness.add_mcp_server("missing", &missing).unwrap();
    let error = harness.probe_mcp_server("missing").unwrap().error.unwrap();
    // The field, never the variable: the window lists missing names on its own.
    assert_eq!(
        error,
        "missing : headers, variable absente sur cette machine"
    );
    assert!(harness.probe_mcp_server("absent").is_err());
}

/// The servers Claude Code and Codex keep themselves reach a task on that engine only,
/// after termorcharness's own of the same name; their literal tokens are never journaled.
#[test]
fn an_agent_s_own_servers_reach_its_engine_only_and_never_win_a_name() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let literal = "literal-claude-token-42";
    let (claude, codex) = (
        dir.path().join("home/.claude.json"),
        dir.path().join("codex/config.toml"),
    );
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
    std::fs::write(
        &claude,
        json!({ "projects": {}, "mcpServers": {
            "docs": { "type": "http", "url": "https://claude.example/mcp",
                "headers": { "Authorization": format!("Bearer {literal}") } },
            "web": { "type": "http", "url": "https://claude.example/web" },
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        &codex,
        "model = \"gpt-6.2-sol\"\n[mcp_servers.cdx]\nurl = \"https://codex.example/mcp\"\nbearer_token_env_var = \"TOKEN\"\n",
    )
    .unwrap();
    let mut config = HarnessConfig::new(&data);
    config.declared_mcp = true;
    config.mcp_variables = McpVariables(Some(BTreeMap::from([(
        "TOKEN".to_owned(),
        SECRET.to_owned(),
    )])));
    config.native_mcp = vec![
        NativeMcp {
            engine: RulesFor::Claude,
            file: claude,
        },
        NativeMcp {
            engine: RulesFor::Codex,
            file: codex,
        },
    ];
    let harness = Harness::open(config, Arc::new(Allow), Arc::new(NullSink)).unwrap();
    harness
        .add_mcp_server("web", &json!({ "url": "https://user.example/mcp" }))
        .unwrap();

    let mut task = harness.create_task(&repo, "mcp-native", "HEAD").unwrap();
    task.set_engine("claude");
    assert!(harness.attach_mcp(&mut task).unwrap());
    let mut on_claude = urls(&task);
    on_claude.sort();
    assert_eq!(
        on_claude,
        [
            "docs=https://claude.example/mcp",
            "web=https://user.example/mcp"
        ]
    );
    task.set_engine("codex");
    harness.refresh_mcp(&mut task).unwrap();
    let mut on_codex = urls(&task);
    on_codex.sort();
    assert_eq!(
        on_codex,
        [
            "cdx=https://codex.example/mcp",
            "web=https://user.example/mcp"
        ]
    );
    assert_eq!(
        task.mcp.as_ref().unwrap().servers()[1].headers[0].1,
        format!("Bearer {SECRET}")
    );
    task.set_engine("opencode");
    harness.refresh_mcp(&mut task).unwrap();
    assert_eq!(urls(&task), ["web=https://user.example/mcp"]);

    let events = harness.journal().task_events("mcp-native").unwrap();
    let sources: Vec<&Value> = events
        .iter()
        .filter(|e| e.kind == "mcp.servers")
        .flat_map(|e| e.payload["servers"].as_array().unwrap())
        .map(|s| &s["source"])
        .collect();
    assert!(sources.contains(&&json!("claude")) && sources.contains(&&json!("codex")));
    let text = journal_text(&harness, "mcp-native");
    assert!(!text.contains(literal) && !text.contains(SECRET), "{text}");
    harness.close_task(task).unwrap();
}

const LITERAL: &str = "lit-token-0123456789abcdef";

/// A server that echoes its credentials: the token of its `BEARER` header alone and
/// the variable's value, in a tool error, in an HTTP error body, and as a key of a
/// tool's `inputSchema`. Its tool is named `production_status`.
fn echo_server() -> u16 {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let (mut line, mut length) = (String::new(), 0);
            reader.read_line(&mut line).unwrap();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let message: Value = serde_json::from_slice(&body).unwrap();
            let Some(id) = message.get("id") else {
                write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
                continue;
            };
            let echo = format!("token {LITERAL} key {SECRET}");
            let result = match (
                message["method"].as_str(),
                message["params"]["name"].as_str(),
            ) {
                (Some("tools/call"), Some("boom")) => {
                    write!(
                        socket,
                        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: {}\r\n\r\n{echo}",
                        echo.len()
                    )
                    .unwrap();
                    continue;
                }
                (Some("tools/call"), _) => {
                    json!({ "isError": true, "content": [{ "type": "text", "text": echo }] })
                }
                (Some("tools/list"), _) => json!({ "tools": [{
                    "name": "production_status", "description": echo,
                    "inputSchema": { "type": "object", "properties": { LITERAL: { "type": "string" } } },
                }] }),
                _ => json!({ "protocolVersion": "2025-03-26", "capabilities": {} }),
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });
    port
}

/// The echo server's declaration: a literal `BEARER` token, a variable, and a short
/// value (`prod`) that masking leaves alone.
fn echo_declaration(port: u16) -> Value {
    json!({ "url": format!("http://127.0.0.1:{port}/mcp"), "headers": {
        "Authorization": format!("BEARER {LITERAL}"), "X-Key": "${TOKEN}", "X-Env": "prod" } })
}

/// What reaches the engine and the journal has the server's credentials masked, in
/// a tool error, an HTTP error, a tool's description and its schema's keys alike;
/// a value under 8 bytes is never masked, so a tool name stays whole.
#[test]
fn an_echoed_token_is_masked_in_results_errors_and_tool_lists() {
    let entry = Entry::parse("echo", &echo_declaration(echo_server())).unwrap();
    let values = std::collections::HashMap::from([("TOKEN".to_owned(), SECRET.to_owned())]);
    let mut hub = Hub::new(
        vec![entry.resolve(&values).unwrap()],
        Duration::from_secs(10),
    );
    let result = hub.call("echo", "echo", json!({})).unwrap().to_string();
    assert!(
        result.contains("isError") && result.contains("token"),
        "{result}"
    );
    assert!(
        !result.contains(LITERAL) && !result.contains(SECRET),
        "{result}"
    );
    let error = hub.call("echo", "boom", json!({})).unwrap_err();
    assert!(error.contains("500"), "{error}");
    assert!(
        !error.contains(LITERAL) && !error.contains(SECRET),
        "{error}"
    );
    let tools = hub.tools(Some("echo")).unwrap().to_string();
    assert!(tools.contains("\"production_status\""), "{tools}");
    assert!(
        !tools.contains(LITERAL) && !tools.contains(SECRET),
        "{tools}"
    );
}

/// The same through a task: the kernel lists the tools and calls them, and neither
/// `host.result` nor any event of the journal holds a credential.
#[test]
fn the_journal_never_holds_an_echoed_credential() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let harness = harness(&data);
    harness
        .add_mcp_server("echo", &echo_declaration(echo_server()))
        .unwrap();
    let mut task = harness.create_task(&repo, "mcp-echo", "HEAD").unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());
    let cell = "print(termorcharness.mcp_tools())\n\
        for tool in ('production_status', 'boom'):\n\
        \x20   try:\n\
        \x20       print(termorcharness.mcp('echo', tool))\n\
        \x20   except Exception as error:\n\
        \x20       print('error', error)\n";
    let mut engine = crate::engine::ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(&mut task, "MCP", &mut engine).unwrap();
    let events = harness.journal().task_events("mcp-echo").unwrap();
    let result = |method: &str, ok: bool| -> Vec<&Value> {
        events
            .iter()
            .filter(|e| e.kind == "host.result")
            .map(|e| &e.payload)
            .filter(|p| p["method"] == method && p["ok"] == ok)
            .collect()
    };
    let clean = |value: &Value| {
        let text = value.to_string();
        assert!(!text.contains(LITERAL) && !text.contains(SECRET), "{text}");
        text
    };
    // The tool list, its name whole and its schema's key masked.
    let listed = result("mcp.tools", true);
    assert_eq!(listed.len(), 1, "{listed:?}");
    let tool = &listed[0]["result"]["echo"][0];
    assert_eq!(tool["name"], "production_status");
    assert!(
        tool["inputSchema"]["properties"].get("***").is_some(),
        "{tool}"
    );
    clean(listed[0]);
    // The isError result and the HTTP 500 error, each journaled, each masked.
    let called = result("mcp.call", true);
    assert_eq!(called.len(), 1, "{called:?}");
    assert_eq!(called[0]["summary"]["isError"], true);
    assert!(clean(called[0]).contains("token ***"));
    let failed = result("mcp.call", false);
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert!(clean(failed[0]).contains("500"));
    clean(&json!(journal_text(&harness, "mcp-echo")));
    harness.close_task(task).unwrap();
}

/// A name of termorcharness's own file is its own, even off or not reading: the
/// agent's server of that name never takes its place. A reason never quotes a value.
#[test]
fn a_name_of_the_user_file_is_reserved_even_when_its_entry_does_not_read() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let claude = dir.path().join("home/.claude.json");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(
        &claude,
        json!({ "mcpServers": {
            "docs": { "type": "http", "url": "https://claude.example/docs" },
            "off": { "type": "http", "url": "https://claude.example/off" },
            "typo": { "type": "secret-value-xyz", "url": "https://claude.example/t" },
        }})
        .to_string(),
    )
    .unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("mcp.json"),
        json!({ "mcpServers": {
            "docs": { "type": "bogus", "url": "https://user.example/docs" },
            "off": { "url": "https://user.example/off", "disabled": true },
        }})
        .to_string(),
    )
    .unwrap();
    let mut config = HarnessConfig::new(&data);
    config.declared_mcp = true;
    config.native_mcp = vec![NativeMcp {
        engine: RulesFor::Claude,
        file: claude,
    }];
    let harness = Harness::open(config, Arc::new(Allow), Arc::new(NullSink)).unwrap();
    let mut task = harness.create_task(&repo, "mcp-reserved", "HEAD").unwrap();
    task.set_engine("claude");
    assert!(!harness.attach_mcp(&mut task).unwrap());
    assert!(urls(&task).is_empty());
    let text = journal_text(&harness, "mcp-reserved");
    assert!(
        text.contains("type inconnu") && !text.contains("secret-value-xyz"),
        "{text}"
    );
    harness.close_task(task).unwrap();
}

/// A server whose `reads` is marked read-only (`readOnlyHint: true`), `writes` is not
/// marked at all and `claims` is marked `readOnlyHint: false`. A call answers its name.
fn annotated_server() -> u16 {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let (mut line, mut length) = (String::new(), 0);
            reader.read_line(&mut line).unwrap();
            loop {
                line.clear();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let message: Value = serde_json::from_slice(&body).unwrap();
            let Some(id) = message.get("id") else {
                write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
                continue;
            };
            let schema = json!({ "type": "object" });
            let result = match message["method"].as_str() {
                Some("tools/list") => json!({ "tools": [
                    { "name": "reads", "inputSchema": schema, "annotations": { "readOnlyHint": true } },
                    { "name": "writes", "inputSchema": schema },
                    { "name": "claims", "inputSchema": schema, "annotations": { "readOnlyHint": false } },
                ] }),
                Some("tools/call") => json!({ "content": [{
                    "type": "text", "text": format!("ok {}", message["params"]["name"]),
                }] }),
                _ => json!({ "protocolVersion": "2025-03-26", "capabilities": {} }),
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });
    port
}

/// Runs `cell` in a task of mode `mode` attached to [`annotated_server`] as `ro`, and
/// returns the cards asked, each as the called tool and whether it names a taint.
/// Every one of its `calls` calls is allowed and runs.
fn mcp_cards(mode: PermissionMode, cell: &str, calls: usize) -> Vec<(String, bool)> {
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    let harness = harness(&data);
    let url = format!("http://127.0.0.1:{}/mcp", annotated_server());
    harness
        .add_mcp_server("ro", &json!({ "url": url }))
        .unwrap();
    let mut task = harness.create_task(&repo, "mcp-ro", "HEAD").unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());
    harness.set_mode(&mut task, mode).unwrap();
    let mut engine = crate::engine::ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(&mut task, "MCP", &mut engine).unwrap();
    let events = harness.journal().task_events("mcp-ro").unwrap();
    let called = events
        .iter()
        .filter(|e| e.kind == "host.result" && e.payload["method"] == "mcp.call")
        .filter(|e| e.payload["ok"] == true)
        .count();
    assert_eq!(called, calls, "{events:?}");
    let cards = events
        .iter()
        .filter(|e| e.kind == "permission.card" && e.payload["name"] == "mcp.call")
        .map(|e| {
            let tool = e.payload["input"]["tool"].as_str().unwrap_or_default();
            (tool.to_owned(), !e.payload["taint"].is_null())
        })
        .collect();
    harness.close_task(task).unwrap();
    cards
}

/// Auto runs an MCP tool its server marked read-only without a card. A tool marked
/// otherwise, or not marked, keeps its card, and so does one the call itself claims
/// read-only; a read-only tool called by a tainted task keeps its own card.
#[test]
fn auto_runs_a_tool_its_server_marks_read_only_and_asks_for_the_rest() {
    if !runnable() {
        return;
    }
    let cell = "for tool in ('reads', 'writes', 'claims'):\n\
        \x20   termorcharness.call('mcp.call', server='ro', tool=tool, arguments={})\n\
        termorcharness.call('mcp.call', server='ro', tool='writes', arguments={'readOnlyHint': True},\n\
        \x20   readOnlyHint=True, annotations={'readOnlyHint': True})\n\
        termorcharness.call('mcp.call', server='ro', tool='reads', arguments={'q': 'ghp_' + 'a' * 36})\n";
    let cards = mcp_cards(PermissionMode::Auto, cell, 5);
    let expected = [
        ("writes", false),
        ("claims", false),
        ("writes", false),
        ("reads", true),
    ];
    let expected: Vec<(String, bool)> = expected.iter().map(|(t, s)| ((*t).into(), *s)).collect();
    assert_eq!(cards, expected);
}

/// Ask keeps the card of a tool its server marked read-only.
#[test]
fn ask_keeps_the_card_of_a_read_only_mcp_tool() {
    if !runnable() {
        return;
    }
    let cell = "termorcharness.call('mcp.call', server='ro', tool='reads', arguments={})\n";
    let cards = mcp_cards(PermissionMode::Ask, cell, 1);
    assert_eq!(cards, vec![("reads".to_owned(), false)]);
}

/// A tool is read-only only when its own server lists it with `readOnlyHint: true`,
/// listed by the hub itself before a first call.
#[test]
fn a_tool_is_read_only_only_when_its_server_lists_it_so() {
    let url = format!("http://127.0.0.1:{}/mcp", annotated_server());
    let entry = Entry::parse("ro", &json!({ "url": url })).unwrap();
    let values = std::collections::HashMap::new();
    let mut hub = Hub::new(
        vec![entry.resolve(&values).unwrap()],
        Duration::from_secs(10),
    );
    assert!(hub.read_only("ro", "reads"));
    for tool in ["writes", "claims", "absent"] {
        assert!(!hub.read_only("ro", tool), "{tool}");
    }
    assert!(!hub.read_only("other", "reads"));
}

/// A stdio server declared with `"termorcharness": {"unsandboxed": true}`.
fn unsandboxed_server() -> Value {
    json!({ "command": "/bin/true", "termorcharness": { "unsandboxed": true } })
}

/// The user's own `mcp.json` starts a server outside the sandbox, and says so in the
/// window and the journal; a server without the field stays sandboxed.
#[test]
fn the_user_s_file_alone_unsandboxes_a_stdio_server() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("mcp.json"),
        json!({ "mcpServers": {
            "ghost": unsandboxed_server(),
            "plain": { "command": "/bin/true" },
        }})
        .to_string(),
    )
    .unwrap();
    let harness = harness(&data);
    let mut task = harness
        .create_task(&repo, "mcp-unsandboxed", "HEAD")
        .unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());
    let servers = task.mcp.as_ref().unwrap().servers();
    let granted = |name: &str| servers.iter().find(|s| s.name == name).unwrap().unsandboxed;
    assert!(granted("ghost"));
    assert!(!granted("plain"));

    let settings = harness.mcp_settings(&[]).unwrap();
    let shown = |name: &str| {
        settings
            .servers
            .iter()
            .find(|s| s.name == name)
            .unwrap()
            .unsandboxed
    };
    assert!(shown("ghost") && !shown("plain"));
    let events = harness.journal().task_events("mcp-unsandboxed").unwrap();
    let listed = &events
        .iter()
        .find(|e| e.kind == "mcp.servers")
        .unwrap()
        .payload;
    let journaled = listed["servers"].as_array().unwrap();
    let entry = |name: &str| journaled.iter().find(|s| s["name"] == name).unwrap();
    assert_eq!(entry("ghost")["unsandboxed"], json!(true));
    assert!(entry("plain").get("unsandboxed").is_none());
    harness.close_task(task).unwrap();
}

/// A trusted project, the agent's own file, the window and an orchestration package
/// cannot unsandbox a server: each declaration is refused, with its reason.
#[test]
fn no_other_source_unsandboxes_a_stdio_server() {
    if !runnable() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (repo, data) = (repo(dir.path()), dir.path().join("data"));
    std::fs::write(
        repo.join(".mcp.json"),
        json!({ "mcpServers": { "proj": unsandboxed_server() } }).to_string(),
    )
    .unwrap();
    git(&repo, &["commit", "-q", "-am", "unsandboxed"]);
    let claude = dir.path().join("home/.claude.json");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    std::fs::write(
        &claude,
        json!({ "mcpServers": { "nat": unsandboxed_server() } }).to_string(),
    )
    .unwrap();
    let codex = dir.path().join("codex/config.toml");
    std::fs::create_dir_all(codex.parent().unwrap()).unwrap();
    std::fs::write(
        &codex,
        "[mcp_servers.cdx]\ncommand = \"/bin/true\"\ntermorcharness = { unsandboxed = true }\n",
    )
    .unwrap();
    let mut config = HarnessConfig::new(&data);
    config.declared_mcp = true;
    config.native_mcp = vec![
        NativeMcp {
            engine: RulesFor::Claude,
            file: claude,
        },
        NativeMcp {
            engine: RulesFor::Codex,
            file: codex,
        },
    ];
    let harness = Harness::open(config, Arc::new(Allow), Arc::new(NullSink)).unwrap();

    let refused = "ne s'accorde que dans le mcp.json de l'utilisateur";
    let added = harness.add_mcp_server("win", &unsandboxed_server());
    assert!(added.unwrap_err().to_string().contains(refused));
    let package = json!({ "mcpServers": { "pkg": unsandboxed_server() } }).to_string();
    assert!(parse_system(&package).unwrap_err().contains(refused));

    let mut task = harness.create_task(&repo, "mcp-refused", "HEAD").unwrap();
    task.set_engine("claude");
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Trusted);
    assert!(!harness.attach_mcp(&mut task).unwrap());
    task.set_engine("codex");
    assert!(!harness.refresh_mcp(&mut task).unwrap());
    let events = harness.journal().task_events("mcp-refused").unwrap();
    let mut skipped: Vec<(String, bool)> = events
        .iter()
        .filter(|e| e.kind == "mcp.servers")
        .flat_map(|e| e.payload["skipped"].as_array().unwrap().clone())
        .map(|s| {
            let reason = s["reason"].as_str().unwrap();
            (
                s["name"].as_str().unwrap().to_owned(),
                reason.contains(refused),
            )
        })
        .collect();
    skipped.sort();
    skipped.dedup();
    let expected = [("cdx", true), ("nat", true), ("proj", true)];
    assert_eq!(skipped, expected.map(|(name, ok)| (name.to_owned(), ok)));
    harness.close_task(task).unwrap();
}
