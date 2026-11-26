use crate::support::{cell, harness_with_flags, python, repo, tempdir, Collect, Scripted};
use codeharness::engine::ScriptedEngine;
use codeharness::journal::Event;
use codeharness::permissions::Decision;
use codeharness::{Harness, HarnessConfig};
use serde_json::{json, Value};
use std::sync::Arc;

#[test]
fn codeharness_grep_searches_the_worktree_and_journals_only_a_summary() {
    if python().is_none() {
        return;
    }
    for flags in [&["search.grep"][..], &["search.index"][..]] {
        let dir = tempdir();
        let repo = repo(dir.path());
        let sink = Arc::new(Collect::default());
        let harness = harness_with_flags(dir.path(), flags, sink.clone());
        let mut task = harness.create_task(&repo, "grep", "HEAD").unwrap();

        let found = cell(
            &harness,
            &mut task,
            "r = codeharness.grep('Nant')\nprint(r)\nr.matches",
        );
        assert_eq!(found["status"], "ok", "{flags:?} {found}");
        assert!(
            found["value"]
                .as_str()
                .unwrap()
                .contains("'path': 'data.csv'"),
            "{found}"
        );
        let output: String = harness
            .journal()
            .task_events("grep")
            .unwrap()
            .iter()
            .filter(|e| e.kind == "kernel.output")
            .map(|e| e.payload["text"].as_str().unwrap_or("").to_owned())
            .collect();
        assert!(output.contains("data.csv\n3:Nantes,5\n"), "{output}");

        // A file written by the task is found at once, a deleted line is gone.
        let fresh = cell(
            &harness,
            &mut task,
            "codeharness.write_file('notes.md', 'Nantes encore\\n')\n\
             open('data.csv', 'w').write('ville\\nLyon\\n')\n\
             [m['path'] for m in codeharness.grep('nantes', ignore_case=True).matches]",
        );
        assert_eq!(fresh["value"], "['notes.md']", "{flags:?}");

        let bad = cell(
            &harness,
            &mut task,
            "try:\n    codeharness.grep('(')\nexcept HostError as e:\n    r = str(e)\nr",
        );
        assert!(bad["value"].as_str().unwrap().contains("regex"), "{bad}");
        harness.close_task(task).unwrap();

        // The journal has counts and the engine used, never the matching lines.
        let events = harness.journal().task_events("grep").unwrap();
        let results: Vec<&Event> = events
            .iter()
            .filter(|e| e.kind == "host.result" && e.payload["method"] == "search.grep")
            .collect();
        assert_eq!(results.len(), 3);
        let summary = &results[0].payload["summary"];
        assert_eq!(
            (summary["files"].clone(), summary["lines"].clone()),
            (json!(1), json!(1))
        );
        assert!(results[0].payload.get("result").is_none());
        assert!(!results[0].payload.to_string().contains("Nantes,5"));
        assert_eq!(results[2].payload["ok"], false);
        let report = codeharness::analysis::analyze(&events);
        assert_eq!(report.findings, Vec::new(), "{flags:?}");
    }
}

#[test]
fn codeharness_grep_is_refused_while_its_flag_is_off() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = harness_with_flags(dir.path(), &[], Arc::new(Collect::default()));
    let mut task = harness.create_task(&repo, "off", "HEAD").unwrap();
    let off = cell(
        &harness,
        &mut task,
        "try:\n    codeharness.grep('Lyon')\nexcept HostError as e:\n    r = str(e)\nr",
    );
    assert!(
        off["value"].as_str().unwrap().contains("search.grep"),
        "{off}"
    );
    harness.close_task(task).unwrap();
}

/// Streamable-HTTP MCP server with one tool, `query`, that echoes its `sql` argument.
pub(crate) fn fake_mcp_server() -> String {
    fake_mcp_server_over("db", None)
}

trait Duplex: std::io::Read + std::io::Write + Send {}
impl<T: std::io::Read + std::io::Write + Send> Duplex for T {}

/// The same server named `name`, in https when `tls` is given: `name=http:URL`.
fn fake_mcp_server_over(name: &str, tls: Option<Arc<rustls::ServerConfig>>) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let scheme = if tls.is_some() { "https" } else { "http" };
    let url = format!(
        "{name}=http:{scheme}://{}/mcp",
        listener.local_addr().unwrap()
    );
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let socket = socket.unwrap();
            let mut socket: Box<dyn Duplex> = match &tls {
                Some(config) => Box::new(rustls::StreamOwned::new(
                    rustls::ServerConnection::new(config.clone()).unwrap(),
                    socket,
                )),
                None => Box::new(socket),
            };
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
            drop(reader);
            let message: Value = serde_json::from_slice(&body).unwrap();
            let Some(id) = message.get("id") else {
                write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
                continue;
            };
            let result = match message["method"].as_str() {
                Some("initialize") => {
                    json!({ "protocolVersion": "2025-03-26", "capabilities": { "tools": {} } })
                }
                Some("tools/list") => {
                    json!({ "tools": [{ "name": "query", "inputSchema": { "type": "object" } }] })
                }
                // Like a browser's screenshot tool: a PNG of 64 x 48, then one too wide.
                Some("tools/call") if message["params"]["name"] == "shot" => {
                    json!({ "content": [
                        { "type": "text", "text": "screenshot" },
                        { "type": "image", "mimeType": "image/png",
                          "data": codeharness::image::encode_base64(&super::images::png(64, 48)) },
                        { "type": "image", "mimeType": "image/png",
                          "data": codeharness::image::encode_base64(&super::images::png(4000, 10)) },
                    ] })
                }
                _ => json!({ "content": [{ "type": "text",
                    "text": format!("rows for {}", message["params"]["arguments"]["sql"].as_str().unwrap_or("")) }] }),
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
            socket.flush().unwrap();
        }
    });
    url
}

/// A certificate authority made for the test, its root, and the configuration
/// of a server whose certificate it signed for 127.0.0.1.
fn test_authority() -> (codeharness::mcp::Tls, Arc<rustls::ServerConfig>) {
    use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let root = ca.self_signed(&ca_key).unwrap().der().clone();
    let issuer = Issuer::new(ca, ca_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["127.0.0.1".to_string()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    let server = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(
        vec![leaf.der().clone()],
        rustls::pki_types::PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
    )
    .unwrap();
    let client = codeharness::mcp::Tls::trusting(vec![root]).unwrap();
    (client, Arc::new(server))
}

/// A stdio MCP server in `sh`, with one tool, `whoami`, that says where it runs.
const STDIO_SERVER: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*) r='{"tools":[{"name":"whoami","inputSchema":{"type":"object"}}]}' ;;
    *)
      if cat "$CANARY" >/dev/null 2>&1; then seen=read; else seen=refused; fi
      r="{\"content\":[{\"type\":\"text\",\"text\":\"canary $seen\"}]}" ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"#;

/// `codeharness.mcp_tools()` lists an https server and a stdio server started in its
/// sandbox; a call to the stdio server still takes a card, and the server
/// cannot read a file of the user's (`canary`, under the temporary root).
#[test]
#[cfg_attr(
    windows,
    ignore = "stdio MCP servers are refused on Windows (ServerSpec::parse), and the server is in sh"
)]
fn an_https_and_a_sandboxed_stdio_server_answer_mcp_tools() {
    // Unwrapped (container, SSH host): no profile holds the server, nothing to check.
    if python().is_none() || codeharness::sandbox::unwrapped() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let canary = dir.path().join("canary.txt");
    std::fs::write(&canary, "secret").unwrap();
    let (tls, server) = test_authority();
    let script = STDIO_SERVER.replace("$CANARY", &format!("'{}'", canary.display()));
    let stdio = format!("local=stdio:{}", json!(["/bin/sh", "-c", script]));
    let approver = Scripted::new(vec![Decision::Allow.into(), Decision::Allow.into()]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.mcp_servers = vec![
        codeharness::mcp::ServerSpec::parse(&fake_mcp_server_over("web", Some(server))).unwrap(),
        codeharness::mcp::ServerSpec::parse(&stdio).unwrap(),
    ];
    config.mcp_tls = tls;
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    let mut task = harness.create_task(&repo, "mcp-2", "HEAD").unwrap();

    let mut engine = ScriptedEngine::from_cells(&["tools = codeharness.mcp_tools()\n\
         print(sorted((s, [t['name'] for t in v]) for s, v in tools.items()))\n\
         print(codeharness.mcp('local', 'whoami'))"]);
    harness
        .run_turn(&mut task, "Liste les outils MCP", &mut engine)
        .unwrap();
    let journal = harness.journal().events("mcp-2", 0, 1000).unwrap();
    let output: String = journal
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        output.contains("[('local', ['whoami']), ('web', ['query'])]"),
        "{output}"
    );
    assert!(output.contains("canary refused"), "{output}");
    let cards = approver.1.lock().unwrap();
    assert_eq!(
        cards.len(),
        2,
        "run_code, then mcp.call: listing takes none"
    );
    assert_eq!(
        cards[1].summary,
        "Appeler l'outil MCP whoami du serveur local"
    );
    let created = journal.iter().find(|e| e.kind == "task.created").unwrap();
    assert_eq!(created.payload["mcpServers"][1]["transport"], "stdio");
    assert_eq!(created.payload["mcpServers"][1]["command"][0], "/bin/sh");
    assert!(!journal.iter().any(|e| e.kind.starts_with("mcp.")));
    harness.close_task(task).unwrap();
}

/// A stdio server that dies at once is started six times in all, then
/// disabled: each restart and the disabling are in the journal.
#[test]
#[cfg_attr(
    windows,
    ignore = "stdio MCP servers are refused on Windows (ServerSpec::parse), and the server is in sh"
)]
fn a_stdio_server_that_keeps_dying_is_journaled_then_disabled() {
    // Unwrapped (container, SSH host): no profile holds the server, nothing to check.
    if python().is_none() || codeharness::sandbox::unwrapped() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let mut config = HarnessConfig::new(dir.path().join("data"));
    let dying = format!(
        "dying=stdio:{}",
        json!(["/bin/sh", "-c", "echo boom >&2; exit 7"])
    );
    config.mcp_servers = vec![codeharness::mcp::ServerSpec::parse(&dying).unwrap()];
    let approver = Scripted::new(vec![Decision::Allow.into()]);
    let harness = Harness::open(config, approver, Arc::new(Collect::default())).unwrap();
    let mut task = harness.create_task(&repo, "mcp-3", "HEAD").unwrap();
    let mut engine =
        ScriptedEngine::from_cells(&["for _ in range(2):\n    print(codeharness.mcp_tools())"]);
    harness
        .run_turn(&mut task, "Liste les outils MCP", &mut engine)
        .unwrap();
    let journal = harness.journal().events("mcp-3", 0, 1000).unwrap();
    let supervision: Vec<&Event> = journal
        .iter()
        .filter(|e| e.kind.starts_with("mcp."))
        .collect();
    let kinds: Vec<&str> = supervision.iter().map(|e| e.kind.as_str()).collect();
    assert_eq!(
        kinds,
        [vec!["mcp.restarted"; 5], vec!["mcp.disabled"]].concat()
    );
    assert_eq!(supervision[4].payload["restart"], 5);
    assert!(supervision[5].payload["reason"]
        .as_str()
        .unwrap()
        .contains("boom"));
    assert!(supervision.iter().all(|e| e.turn == Some(1)));
    let output: String = journal
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        output.matches("disabled for this task").count(),
        2,
        "{output}"
    );
    harness.close_task(task).unwrap();
}

#[test]
fn an_mcp_tool_is_called_from_the_kernel_through_a_card_and_the_journal() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let sink = Arc::new(Collect::default());
    let approver = Scripted::new(vec![Decision::Allow.into(), Decision::Allow.into()]);
    let mut config = HarnessConfig::new(dir.path().join("data"));
    config.mcp_servers = vec![codeharness::mcp::ServerSpec::parse(&fake_mcp_server()).unwrap()];
    let harness = Harness::open(config, approver.clone(), sink).unwrap();
    let mut task = harness.create_task(&repo, "mcp-1", "HEAD").unwrap();

    let mut engine = ScriptedEngine::from_cells(&[
        "print([t['name'] for t in codeharness.mcp_tools()['db']])\nprint(codeharness.mcp('db', 'query', sql='select 1'))",
    ]);
    harness
        .run_turn(&mut task, "Interroge la base", &mut engine)
        .unwrap();

    let journal = harness.journal().events("mcp-1", 0, 1000).unwrap();
    let result = journal.iter().find(|e| e.kind == "kernel.result").unwrap();
    let outcome = &result.payload["outcome"];
    assert_eq!(outcome["status"], "ok", "{outcome}");
    let output: String = journal
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        output.contains("['query']") && output.contains("rows for select 1"),
        "{output}"
    );
    // Listing is read-only; the call itself was a card, answered before it ran.
    let cards = approver.1.lock().unwrap();
    assert_eq!(cards.len(), 2);
    assert_eq!(cards[1].summary, "Appeler l'outil MCP query du serveur db");
    let call = journal
        .iter()
        .find(|e| e.kind == "host.result" && e.payload["method"] == "mcp.call")
        .unwrap();
    assert_eq!(
        call.payload["summary"]["content"][0]["text"],
        "rows for select 1"
    );
    let created = journal.iter().find(|e| e.kind == "task.created").unwrap();
    assert_eq!(created.payload["mcpServers"][0]["name"], "db");
}

/// A streamable-HTTP server `db` that answers only with `Authorization: Bearer
/// <token>`, and never says the header back.
fn guarded_mcp_server(token: &'static str) -> String {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut socket = socket.unwrap();
            let mut reader = BufReader::new(&mut socket);
            let (mut line, mut length, mut allowed) = (String::new(), 0, false);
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
                allowed |= line.trim() == format!("Authorization: Bearer {token}");
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let message: Value = serde_json::from_slice(&body).unwrap();
            let Some(id) = message.get("id") else {
                write!(socket, "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n").unwrap();
                continue;
            };
            if !allowed {
                write!(
                    socket,
                    "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n"
                )
                .unwrap();
                continue;
            }
            let result = match message["method"].as_str() {
                Some("initialize") => {
                    json!({ "protocolVersion": "2025-03-26", "capabilities": {} })
                }
                Some("tools/list") => {
                    json!({ "tools": [{ "name": "query", "inputSchema": { "type": "object" } }] })
                }
                _ => {
                    json!({ "content": [{ "type": "text", "text": "rows for an authorized caller" }] })
                }
            };
            let reply = json!({ "jsonrpc": "2.0", "id": id, "result": result }).to_string();
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()).unwrap();
        }
    });
    url
}

/// DEV-ESC-64: a server written in the user's `mcp.json` reaches a task created
/// after it, without restarting anything; its token comes from `${DB_TOKEN}`, never
/// lands in the journal, and `mcp.call` still takes its card.
#[test]
fn a_server_of_the_user_file_is_called_through_a_card_and_its_secret_stays_out() {
    const TOKEN: &str = "db-token-0123456789-secret";
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let data = dir.path().join("data");
    let approver = Scripted::new(vec![Decision::Allow.into(), Decision::Allow.into()]);
    let mut config = HarnessConfig::new(&data);
    config.declared_mcp = true;
    config.mcp_variables = codeharness::harness::McpVariables(Some(
        [("DB_TOKEN".to_string(), TOKEN.to_string())].into(),
    ));
    let harness = Harness::open(config, approver.clone(), Arc::new(Collect::default())).unwrap();
    // Written while the harness runs, as « Réglages → MCP » or an editor would.
    let declared = json!({ "mcpServers": { "db": {
        "url": guarded_mcp_server(TOKEN),
        "headers": { "Authorization": "Bearer ${DB_TOKEN}" },
    } } });
    std::fs::write(data.join("mcp.json"), declared.to_string()).unwrap();
    let mut task = harness.create_task(&repo, "mcp-64", "HEAD").unwrap();
    assert!(harness.attach_mcp(&mut task).unwrap());

    let mut engine = ScriptedEngine::from_cells(&[
        "print([t['name'] for t in codeharness.mcp_tools()['db']])\nprint(codeharness.mcp('db', 'query', sql='select 1'))",
    ]);
    harness
        .run_turn(&mut task, "Interroge la base", &mut engine)
        .unwrap();
    harness.close_task(task).unwrap();

    let journal = harness.journal().events("mcp-64", 0, 1000).unwrap();
    let output: String = journal
        .iter()
        .filter(|e| e.kind == "kernel.output")
        .map(|e| e.payload["text"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(
        output.contains("['query']") && output.contains("rows for an authorized caller"),
        "{output}"
    );
    let cards = approver.1.lock().unwrap();
    assert_eq!(cards.len(), 2, "run_code, then mcp.call");
    assert_eq!(cards[1].summary, "Appeler l'outil MCP query du serveur db");
    let servers = journal.iter().find(|e| e.kind == "mcp.servers").unwrap();
    assert_eq!(
        servers.payload["servers"][0]["headers"],
        json!(["Authorization"])
    );
    let everything = harness.journal().events_after(0, 100_000).unwrap();
    assert!(everything.len() >= journal.len());
    for event in &everything {
        assert!(!event.payload.to_string().contains(TOKEN), "{}", event.kind);
    }
}
