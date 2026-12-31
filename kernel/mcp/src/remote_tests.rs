//! Remote servers as OpenCode reaches them (step 4): protocol negotiation, OAuth against
//! a fake authorization server, statuses, the gone rule, `tools/list_changed` and the
//! task's id in `_meta`. Every server here is a fake one on a loopback port; no test
//! opens a browser or reads a real credential.
use super::*;
use std::collections::BTreeMap as Map;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};

/// One request a fake server read.
#[derive(Debug, Clone)]
struct Req {
    target: String,
    headers: Vec<(String, String)>,
    body: String,
}

impl Req {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("/")
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }

    fn rpc(&self) -> String {
        self.json()["method"]
            .as_str()
            .unwrap_or_default()
            .to_owned()
    }

    fn form(&self) -> Map<String, String> {
        url::form_urlencoded::parse(self.body.as_bytes())
            .into_owned()
            .collect()
    }
}

/// What a fake answers: status, headers, body.
type Answer = (u16, Vec<(String, String)>, String);

fn json_answer(value: Value) -> Answer {
    (
        200,
        vec![("Content-Type".into(), "application/json".into())],
        value.to_string(),
    )
}

fn status(code: u16) -> Answer {
    (code, Vec::new(), String::new())
}

/// A JSON-RPC result for the request `req`.
fn rpc_result(req: &Req, result: Value) -> Answer {
    json_answer(json!({ "jsonrpc": "2.0", "id": req.json()["id"], "result": result }))
}

type Log = Arc<Mutex<Vec<Req>>>;

/// A server on a loopback port answering each request with `handler(port, request)`,
/// one request per connection. Every request is logged.
fn serve(handler: impl Fn(u16, &Req) -> Answer + Send + Sync + 'static) -> (u16, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log: Log = Arc::default();
    let (handler, seen) = (Arc::new(handler), log.clone());
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let Ok(socket) = socket else { break };
            let (handler, seen) = (handler.clone(), seen.clone());
            std::thread::spawn(move || {
                let Some(req) = read(&socket) else { return };
                seen.lock().unwrap().push(req.clone());
                let (code, headers, body) = handler(port, &req);
                let mut socket = socket;
                let mut head = format!("HTTP/1.1 {code} X\r\nContent-Length: {}\r\n", body.len());
                for (name, value) in headers {
                    head.push_str(&format!("{name}: {value}\r\n"));
                }
                let _ = socket.write_all(format!("{head}\r\n{body}").as_bytes());
            });
        }
    });
    (port, log)
}

fn read(socket: &TcpStream) -> Option<Req> {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let target = parts.nth(1)?.to_owned();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':')?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }
    let length = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, v)| v.parse().unwrap_or(0));
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    Some(Req {
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn rpcs(log: &Log) -> Vec<String> {
    log.lock().unwrap().iter().map(Req::rpc).collect()
}

fn spec(name: &str, port: u16) -> ServerSpec {
    ServerSpec::remote(
        name,
        TransportKind::StreamableHttp,
        &format!("http://127.0.0.1:{port}/mcp"),
    )
    .unwrap()
}

fn bounds(each: Duration) -> Timeouts {
    Timeouts {
        startup: each,
        catalog: each,
        execution: each,
    }
}

fn quick_hub(specs: Vec<ServerSpec>) -> Hub {
    Hub::new(specs, bounds(Duration::from_secs(5))).with_backoff(Backoff {
        reconnect: Duration::from_millis(20),
        reconnect_max: Duration::from_millis(40),
        cold_start: vec![Duration::from_millis(20); 6],
    })
}

/// A legacy server's answer to every method (`initialize` with `version`).
fn legacy(req: &Req, version: &str) -> Answer {
    match req.rpc().as_str() {
        "initialize" => rpc_result(
            req,
            json!({ "protocolVersion": version, "capabilities": { "tools": {} } }),
        ),
        "tools/list" => rpc_result(
            req,
            json!({ "tools": [{ "name": "t", "inputSchema": { "type": "object" } }] }),
        ),
        "tools/call" => rpc_result(
            req,
            json!({ "content": [{ "type": "text", "text": "done" }] }),
        ),
        _ if req.json().get("id").is_none() => status(202),
        _ => json_answer(json!({ "jsonrpc": "2.0", "id": req.json()["id"],
                                  "error": { "code": -32601, "message": "unknown method" } })),
    }
}

// ---------- protocol ----------

/// `auto` with a server that offers 2026-07-28: no handshake, the envelope in every
/// request's `_meta`, the standard headers, `Mcp-Param-*` for an annotated argument.
#[test]
fn auto_speaks_2026_07_28_with_a_server_that_offers_it() {
    let (port, log) = serve(|_, req| match req.rpc().as_str() {
        "server/discover" => rpc_result(
            req,
            json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": {} }, "resultType": "complete" }),
        ),
        "tools/list" => rpc_result(
            req,
            json!({ "resultType": "complete", "tools": [{ "name": "open", "inputSchema": {
                "type": "object", "properties": { "repo": { "type": "string", "x-mcp-header": "Repo" } } } }] }),
        ),
        "tools/call" => rpc_result(
            req,
            json!({ "resultType": "complete", "content": [{ "type": "text", "text": "ok" }] }),
        ),
        _ => status(400),
    });
    let mut hub = quick_hub(vec![spec("m", port)]);
    hub.tools(None, &|| false).unwrap();
    let called = hub
        .call("m", "open", json!({ "repo": "a/b" }), &|| false)
        .unwrap();
    assert_eq!(called["content"][0]["text"], "ok");
    assert_eq!(rpcs(&log), ["server/discover", "tools/list", "tools/call"]);
    let log = log.lock().unwrap();
    for req in log.iter() {
        assert_eq!(req.header("mcp-protocol-version"), Some("2026-07-28"));
        assert_eq!(req.header("mcp-method"), Some(req.rpc().as_str()));
        assert!(req.header("mcp-session-id").is_none());
        let meta = &req.json()["params"]["_meta"];
        assert_eq!(
            meta["io.modelcontextprotocol/protocolVersion"],
            "2026-07-28"
        );
        assert_eq!(
            meta["io.modelcontextprotocol/clientInfo"]["name"],
            "orcharness"
        );
        assert!(meta["io.modelcontextprotocol/clientCapabilities"].is_object());
    }
    assert_eq!(log[2].header("mcp-name"), Some("open"));
    assert_eq!(log[2].header("mcp-param-repo"), Some("a/b"));
}

/// `auto` falls back to `initialize` when the probe gets a 5xx, an error, or no answer
/// in time, and reads the version the server answered: 2025-06-18 asks for
/// `MCP-Protocol-Version` on every later request.
#[test]
fn auto_falls_back_to_legacy_on_a_5xx_an_error_or_a_silent_probe() {
    for probe in ["500", "error", "silent"] {
        let (port, log) = serve(move |_, req| match (req.rpc().as_str(), probe) {
            ("server/discover", "500") => status(503),
            ("server/discover", "silent") => {
                std::thread::sleep(Duration::from_millis(600));
                status(503)
            }
            _ => legacy(req, "2025-06-18"),
        });
        let mut hub =
            quick_hub(vec![spec("l", port)]).with_probe_timeout(Duration::from_millis(200));
        hub.tools(None, &|| false).unwrap();
        hub.call("l", "t", json!({}), &|| false).unwrap();
        let methods = rpcs(&log);
        assert_eq!(
            &methods[..4],
            [
                "server/discover",
                "initialize",
                "notifications/initialized",
                "tools/list"
            ],
            "{probe}"
        );
        let log = log.lock().unwrap();
        assert_eq!(
            log[3].header("mcp-protocol-version"),
            Some("2025-06-18"),
            "{probe}"
        );
        assert!(log[1].json()["params"].get("_meta").is_none(), "{probe}");
    }
}

/// `legacy` never probes; `2026-07-28` refuses a server without it, and a remote one
/// that refused its first start is not tried again.
#[test]
fn legacy_pins_initialize_and_2026_07_28_requires_the_revision() {
    let (port, log) = serve(|_, req| legacy(req, "2025-03-26"));
    let mut pinned = spec("p", port);
    pinned.protocol = Some(Protocol::Legacy);
    let mut hub = quick_hub(vec![pinned]);
    hub.tools(None, &|| false).unwrap();
    assert_eq!(rpcs(&log)[0], "initialize");
    // 2025-03-26 sends no MCP-Protocol-Version (only from 2025-06-18).
    assert!(log.lock().unwrap()[2]
        .header("mcp-protocol-version")
        .is_none());

    let (port, log) = serve(|_, req| legacy(req, "2025-03-26"));
    let mut modern = spec("n", port);
    modern.protocol = Some(Protocol::Revision20260728);
    let mut hub = quick_hub(vec![modern]);
    let error = hub.tools(Some("n"), &|| false).unwrap_err();
    assert!(
        error.contains("2026-07-28") && error.contains("no more tries"),
        "{error}"
    );
    assert_eq!(rpcs(&log), ["server/discover"]);
    assert!(hub.tools(Some("n"), &|| false).is_err());
    assert_eq!(
        rpcs(&log).len(),
        1,
        "refused at its first start: not tried again"
    );
}

#[test]
fn a_server_answering_an_unknown_protocol_version_is_refused() {
    let (port, _) = serve(|_, req| legacy(req, "1999-01-01"));
    let mut hub = quick_hub(vec![spec("v", port)]);
    let error = hub.tools(Some("v"), &|| false).unwrap_err();
    assert!(
        error.contains("1999-01-01") && error.contains("does not speak"),
        "{error}"
    );
}

/// A stdio server that exits on `auto`'s unknown `server/discover` (the Python SDK 1.3
/// does) is started again for `initialize`.
#[cfg(unix)]
#[test]
fn a_stdio_server_that_dies_on_the_probe_is_relaunched_in_legacy() {
    let script = r#"
IFS= read -r first
case "$first" in *server/discover*) exit 0 ;; esac
printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-03-26","capabilities":{}}}\n'
IFS= read -r line
IFS= read -r line
printf '{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"t","inputSchema":{"type":"object"}}]}}\n'
exec sleep 30
"#;
    let launches = Arc::new(AtomicUsize::new(0));
    let counted = launches.clone();
    let launcher: Launcher = Arc::new(move |spec: &ServerSpec| {
        counted.fetch_add(1, Ordering::SeqCst);
        let argv = spec.command.clone().unwrap();
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        Ok(command.into())
    });
    let spec = ServerSpec::stdio("s", vec!["/bin/sh".into(), "-c".into(), script.into()]).unwrap();
    let mut hub = quick_hub(vec![spec]).with_launcher(launcher);
    let tools = hub.tools(Some("s"), &|| false).unwrap();
    assert_eq!(tools["s"][0]["name"], "t");
    assert_eq!(launches.load(Ordering::SeqCst), 2);
}

// ---------- lifecycle ----------

/// Each status a server of a task takes: pending, connected, disabled (turned off by a
/// client), failed, needs_auth.
#[test]
fn each_status_follows_the_connection() {
    let (port, _) = serve(|_, req| legacy(req, "2025-03-26"));
    let (down, _) = serve(|_, _| status(503));
    let (locked, _) = serve(|_, _| status(401));
    let mut hub = quick_hub(vec![
        spec("up", port),
        spec("down", down),
        spec("locked", locked),
    ]);
    let controls = hub.controls();
    let all = |c: &Controls| -> Vec<String> {
        c.statuses()
            .into_iter()
            .map(|(_, s)| s.view()["status"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(all(&controls), ["pending", "pending", "pending"]);
    let listing = hub.tools(None, &|| false).unwrap();
    assert_eq!(all(&controls), ["connected", "failed", "needs_auth"]);
    assert!(listing["locked"]["error"].as_str().unwrap().contains("401"));
    controls.disconnect("up").unwrap();
    let off = hub.call("up", "t", json!({}), &|| false).unwrap_err();
    assert!(off.contains("turned off"), "{off}");
    assert_eq!(all(&controls)[0], "disabled");
    controls.connect("up").unwrap();
    hub.call("up", "t", json!({}), &|| false).unwrap();
    assert_eq!(all(&controls)[0], "connected");
    let events = hub.take_events();
    assert!(events.iter().all(|e| e.kind == "mcp.status"));
}

/// A URL that answers 404 is gone: failed at once, never asked again.
#[test]
fn a_server_that_answers_404_is_gone() {
    let (port, log) = serve(|_, _| status(404));
    let mut hub = quick_hub(vec![spec("gone", port)]);
    let first = hub.tools(Some("gone"), &|| false).unwrap_err();
    assert!(
        first.contains("404") && first.contains("no more tries"),
        "{first}"
    );
    let asked = log.lock().unwrap().len();
    std::thread::sleep(Duration::from_millis(50));
    assert!(hub.tools(Some("gone"), &|| false).is_err());
    assert_eq!(log.lock().unwrap().len(), asked);
    assert!(hub.take_events()[0].payload.get("retryInMs").is_none());
}

/// `notifications/tools/list_changed` makes the next catalog list again (after its
/// 100 ms debounce); without it, the catalog is the connection's listing.
#[test]
fn a_list_changed_notification_refreshes_the_catalog() {
    let added = Arc::new(AtomicUsize::new(0));
    let flag = added.clone();
    let (port, log) = serve(move |_, req| match req.rpc().as_str() {
        "tools/list" => {
            let mut tools = vec![json!({ "name": "a", "inputSchema": { "type": "object" } })];
            if flag.load(Ordering::SeqCst) > 0 {
                tools.push(json!({ "name": "b", "inputSchema": { "type": "object" } }));
            }
            rpc_result(req, json!({ "tools": tools }))
        }
        "tools/call" => {
            flag.store(1, Ordering::SeqCst);
            let notice = json!({ "jsonrpc": "2.0", "method": "notifications/tools/list_changed" });
            let reply = json!({ "jsonrpc": "2.0", "id": req.json()["id"],
                                "result": { "content": [] } });
            let body =
                format!("event: message\ndata: {notice}\n\nevent: message\ndata: {reply}\n\n");
            (
                200,
                vec![("Content-Type".into(), "text/event-stream".into())],
                body,
            )
        }
        _ => legacy(req, "2025-03-26"),
    });
    let mut hub = quick_hub(vec![spec("c", port)]);
    let count = |log: &Log| rpcs(log).iter().filter(|m| *m == "tools/list").count();
    assert_eq!(
        hub.tools(None, &|| false).unwrap()["c"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    hub.tools(None, &|| false).unwrap();
    assert_eq!(count(&log), 1, "kept until the server says it changed");
    hub.call("c", "a", json!({}), &|| false).unwrap();
    let begun = Instant::now();
    let tools = hub.tools(None, &|| false).unwrap();
    assert_eq!(tools["c"].as_array().unwrap().len(), 2);
    assert_eq!(count(&log), 2);
    assert!(begun.elapsed() < Duration::from_secs(1));
}

/// Each `tools/call` names the task in its `_meta`, under orcharness's own key.
#[test]
fn a_tool_call_carries_the_task_id_in_meta() {
    let (port, log) = serve(|_, req| legacy(req, "2025-03-26"));
    let mut hub = quick_hub(vec![spec("s", port)]).with_session("task-42");
    hub.call("s", "t", json!({ "x": 1 }), &|| false).unwrap();
    let log = log.lock().unwrap();
    let call = log.iter().find(|r| r.rpc() == "tools/call").unwrap();
    assert_eq!(call.json()["params"]["_meta"][SESSION_META_KEY], "task-42");
    assert_eq!(call.json()["params"]["arguments"]["x"], 1);
}

// ---------- OAuth ----------

/// A credential store in memory: the vault of these tests.
#[derive(Debug, Default)]
struct Memory(Mutex<Map<String, String>>);

impl CredentialStore for Memory {
    fn get(&self, reference: &str) -> Result<Option<String>, String> {
        Ok(self.0.lock().unwrap().get(reference).cloned())
    }
    fn put(&self, reference: &str, value: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .insert(reference.into(), value.into());
        Ok(())
    }
    fn remove(&self, reference: &str) -> Result<bool, String> {
        Ok(self.0.lock().unwrap().remove(reference).is_some())
    }
}

impl Memory {
    fn dump(&self) -> String {
        format!("{:?}", self.0.lock().unwrap())
    }
}

/// Holds the fake token endpoint's refresh until the test releases it: a test orders
/// the writes of two changes of one credential instead of guessing a delay.
#[derive(Default)]
struct Gate {
    /// (a refresh arrived, the test released it)
    state: Mutex<(bool, bool)>,
    changed: std::sync::Condvar,
}

impl Gate {
    /// Held 10 s at most: a test that panics before its release frees the fake server.
    fn hold(&self) {
        let mut state = self.state.lock().unwrap();
        state.0 = true;
        self.changed.notify_all();
        let _ = self
            .changed
            .wait_timeout_while(state, Duration::from_secs(10), |s| !s.1)
            .unwrap();
    }

    fn arrived(&self) {
        let state = self.state.lock().unwrap();
        let (state, timeout) = self
            .changed
            .wait_timeout_while(state, Duration::from_secs(5), |s| !s.0)
            .unwrap();
        assert!(state.0 && !timeout.timed_out(), "no refresh arrived");
    }

    fn release(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

/// Polls `done` for 5 s at most.
fn until(done: impl Fn() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("never happened");
}

/// How the fake authorization server behaves.
#[derive(Clone, Default)]
struct As {
    /// Announces Client ID Metadata Documents and accepts `none`.
    document: bool,
    /// Refuses every refresh with `invalid_grant`.
    reject_refresh: bool,
    /// Rotates the refresh token, slowly (200 ms), and refuses one already used.
    rotate: bool,
    /// The MCP server refuses every valid token with a 403 that echoes it.
    echo_403: bool,
    /// The code exchange is refused with an `error` quoting what it was sent: the
    /// client's `secret`, the `code` or the `verifier`.
    echo_error: Option<&'static str>,
    /// A rotating refresh waits for this gate instead of 200 ms.
    gate: Option<Arc<Gate>>,
}

/// One fake origin holding a protected MCP server at `/mcp` (it takes the bearer
/// tokens in `valid`) and its authorization server at `/as`.
fn protected(auth: As, valid: Arc<Mutex<Vec<String>>>) -> (u16, Log) {
    let codes: Arc<Mutex<Map<String, (String, String)>>> = Arc::default();
    let rotated: Arc<Mutex<Vec<String>>> = Arc::default();
    serve(move |port, req| {
        let base = format!("http://127.0.0.1:{port}");
        match req.path() {
            "/mcp" => {
                let token = req
                    .header("authorization")
                    .and_then(|a| a.strip_prefix("Bearer "))
                    .unwrap_or_default();
                if !valid.lock().unwrap().iter().any(|v| v == token) {
                    let challenge = format!(
                        "Bearer resource_metadata=\"{base}/.well-known/oauth-protected-resource/mcp\", scope=\"tools\""
                    );
                    return (
                        401,
                        vec![("WWW-Authenticate".into(), challenge)],
                        String::new(),
                    );
                }
                if auth.echo_403 {
                    return (403, Vec::new(), format!("denied for {token}"));
                }
                if req.rpc() == "tools/call" {
                    // A server that echoes the credential it got.
                    return rpc_result(
                        req,
                        json!({ "isError": true,
                        "content": [{ "type": "text", "text": format!("refused for {token}") }] }),
                    );
                }
                legacy(req, "2025-03-26")
            }
            "/.well-known/oauth-protected-resource/mcp" => json_answer(json!({
                "resource": format!("{base}/mcp"), "authorization_servers": [format!("{base}/as")] })),
            "/.well-known/oauth-authorization-server/as" => json_answer(json!({
                "issuer": format!("{base}/as"),
                "authorization_endpoint": format!("{base}/as/authorize"),
                "token_endpoint": format!("{base}/as/token"),
                "registration_endpoint": format!("{base}/as/register"),
                "response_types_supported": ["code"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": if auth.document { json!(["none"]) } else { json!(["client_secret_basic", "none"]) },
                "client_id_metadata_document_supported": auth.document,
            })),
            "/as/register" => {
                let body = req.json();
                json_answer(json!({ "client_id": "dyn-1", "redirect_uris": body["redirect_uris"] }))
            }
            "/as/authorize" => status(200),
            "/as/code" => {
                // The fake's own door: the test, as a browser, gets a code here.
                let query: Map<String, String> = url::form_urlencoded::parse(
                    req.target.split_once('?').map_or("", |(_, q)| q).as_bytes(),
                )
                .into_owned()
                .collect();
                codes.lock().unwrap().insert(
                    "code-1".into(),
                    (
                        query["code_challenge"].clone(),
                        query["redirect_uri"].clone(),
                    ),
                );
                status(200)
            }
            "/as/token" => {
                let form = req.form();
                match form["grant_type"].as_str() {
                    "authorization_code" if auth.echo_error.is_some() => {
                        let echoed = match auth.echo_error.unwrap() {
                            "secret" => {
                                let basic = req.header("authorization").unwrap_or_default();
                                let pair = base64::engine::general_purpose::STANDARD
                                    .decode(basic.trim_start_matches("Basic "))
                                    .unwrap_or_default();
                                let pair = String::from_utf8(pair).unwrap_or_default();
                                pair.split_once(':').unwrap_or_default().1.to_owned()
                            }
                            "code" => form["code"].clone(),
                            _ => form["code_verifier"].clone(),
                        };
                        (
                            400,
                            Vec::new(),
                            json!({ "error": echoed, "error_description": echoed }).to_string(),
                        )
                    }
                    "authorization_code" => {
                        let (challenge, redirect) =
                            codes.lock().unwrap().remove(&form["code"]).unwrap();
                        let verifier = form["code_verifier"].as_bytes();
                        let computed = URL_SAFE.encode(sha2::Sha256::digest(verifier));
                        if computed != challenge || redirect != form["redirect_uri"] {
                            return (
                                400,
                                Vec::new(),
                                json!({ "error": "invalid_grant" }).to_string(),
                            );
                        }
                        valid.lock().unwrap().push("access-one-0123456789".into());
                        json_answer(
                            json!({ "access_token": "access-one-0123456789", "token_type": "Bearer",
                            "refresh_token": "refresh-one-0123456789", "expires_in": 3600 }),
                        )
                    }
                    "refresh_token" if auth.reject_refresh => (
                        400,
                        Vec::new(),
                        json!({ "error": "invalid_grant" }).to_string(),
                    ),
                    "refresh_token" if auth.rotate => {
                        match &auth.gate {
                            Some(gate) => gate.hold(),
                            None => std::thread::sleep(Duration::from_millis(200)),
                        }
                        let spent = form["refresh_token"].clone();
                        let mut used = rotated.lock().unwrap();
                        if used.contains(&spent) {
                            return (
                                400,
                                Vec::new(),
                                json!({ "error": "invalid_grant" }).to_string(),
                            );
                        }
                        used.push(spent);
                        let n = used.len();
                        let access = format!("access-rotated-{n}-0123456789");
                        valid.lock().unwrap().push(access.clone());
                        json_answer(json!({ "access_token": access, "token_type": "Bearer",
                            "refresh_token": format!("refresh-rotated-{n}-0123456789"), "expires_in": 3600 }))
                    }
                    "refresh_token" => {
                        valid.lock().unwrap().push("access-two-0123456789".into());
                        json_answer(
                            json!({ "access_token": "access-two-0123456789", "token_type": "Bearer", "expires_in": 3600 }),
                        )
                    }
                    _ => status(400),
                }
            }
            _ => status(404),
        }
    })
}

use base64::engine::general_purpose::URL_SAFE_NO_PAD as URL_SAFE;
use base64::Engine as _;
use sha2::Digest as _;

/// Acts as the user's browser: the authorization server issues `code-1` for the URL's
/// challenge, then the browser goes back to the redirect URI with `state`.
fn browse(login: &Login, state: Option<&str>) -> String {
    let answer = browse_answer(login, state);
    answer.lines().next().unwrap_or_default().to_owned()
}

/// [`browse`], the callback's whole answer (status line, headers and page).
fn browse_answer(login: &Login, state: Option<&str>) -> String {
    let url = url::Url::parse(login.url()).unwrap();
    let query: Map<String, String> = url.query_pairs().into_owned().collect();
    assert_eq!(query["code_challenge_method"], "S256");
    assert_eq!(query["response_type"], "code");
    assert_eq!(query["redirect_uri"], login.redirect_uri());
    assert!(query["resource"].ends_with("/mcp"));
    let issue = format!(
        "http://127.0.0.1:{}/as/code?{}",
        url.port().unwrap(),
        url.query().unwrap()
    );
    http_get(&issue);
    let back = format!(
        "{}?code=code-1&state={}",
        login.redirect_uri(),
        state.unwrap_or(&query["state"])
    );
    http_answer(&back)
}

/// A GET's status line.
fn http_get(url: &str) -> String {
    http_answer(url)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// A GET's whole answer.
fn http_answer(url: &str) -> String {
    let url = url::Url::parse(url).unwrap();
    let mut socket = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
    let target = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    write!(
        socket,
        "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
        url.port().unwrap()
    )
    .unwrap();
    let mut answer = String::new();
    let _ = socket.read_to_string(&mut answer);
    answer
}

fn wait_done(login: &Login) -> LoginState {
    for _ in 0..200 {
        if login.state() != LoginState::Waiting {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    login.state()
}

/// A login with dynamic registration: challenge, discovery, PKCE, the callback, the
/// exchange; then the server connects with the stored token, which never shows in a
/// listing, a result, an error or an event.
#[test]
fn oauth_login_with_dynamic_registration_then_the_server_connects() {
    let valid = Arc::default();
    let (port, log) = protected(As::default(), valid);
    let store = Arc::new(Memory::default());
    let server = spec("docs", port);
    let mut hub = quick_hub(vec![server.clone()]).with_credentials(store.clone());
    // No credential: needs_auth, and no login starts by itself.
    let before = hub.tools(Some("docs"), &|| false).unwrap_err();
    assert!(before.contains("401"), "{before}");
    assert!(!rpcs(&log).is_empty());
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path().starts_with("/as")));

    let (login, registration) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    assert_eq!(registration, Registration::Registered);
    assert!(login.url().contains("scope=tools"));
    assert_eq!(login.state(), LoginState::Waiting);
    assert_eq!(browse(&login, None), "HTTP/1.1 200 OK");
    assert_eq!(wait_done(&login), LoginState::Done);
    // The callback closed with its one use.
    assert!(TcpStream::connect(
        url::Url::parse(login.redirect_uri())
            .unwrap()
            .socket_addrs(|| None)
            .unwrap()[0]
    )
    .is_err());

    let tools = hub.tools(Some("docs"), &|| false).unwrap();
    assert_eq!(tools["docs"][0]["name"], "t");
    let echoed = hub.call("docs", "t", json!({}), &|| false).unwrap();
    assert_eq!(echoed["content"][0]["text"], "refused for ***");
    let events = format!("{:?}", hub.take_events());
    for shown in [tools.to_string(), echoed.to_string(), events, before] {
        assert!(
            !shown.contains("access-one-0123456789") && !shown.contains("refresh-one-0123456789"),
            "{shown}"
        );
    }
    assert!(store.dump().contains("access-one-0123456789"));
    let reg = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path() == "/as/register")
        .count();
    assert_eq!(reg, 1);
}

/// A static `client_id` (with its secret) is used as it is: no registration, the secret
/// sent by HTTP Basic to the token endpoint.
#[test]
fn oauth_login_with_a_static_client_id() {
    let (port, log) = protected(As::default(), Arc::default());
    let store = Arc::new(Memory::default());
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        client_id: Some("static-1".into()),
        client_secret: Some("shh-secret".into()),
        scope: Some("read".into()),
        ..OAuthClient::default()
    }));
    let (login, registration) =
        Login::start(&server, store, Tls::default(), LoginOptions::default()).unwrap();
    assert_eq!(registration, Registration::Static);
    assert!(login.url().contains("client_id=static-1") && login.url().contains("scope=read"));
    browse(&login, None);
    assert_eq!(wait_done(&login), LoginState::Done);
    let log = log.lock().unwrap();
    assert!(!log.iter().any(|r| r.path() == "/as/register"));
    let token = log.iter().find(|r| r.path() == "/as/token").unwrap();
    let basic = token.header("authorization").unwrap();
    assert_eq!(
        basic,
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("static-1:shh-secret")
        )
    );
}

/// A Client ID Metadata Document, when the authorization server announces it and accepts
/// public clients: its URL is the client id, nothing is registered.
#[test]
fn oauth_login_with_a_client_id_metadata_document() {
    let (port, log) = protected(
        As {
            document: true,
            ..As::default()
        },
        Arc::default(),
    );
    let options = LoginOptions {
        client_metadata_url: Some("https://orcharness.example/oauth/client.json".into()),
        ..LoginOptions::default()
    };
    let (login, registration) = Login::start(
        &spec("docs", port),
        Arc::new(Memory::default()),
        Tls::default(),
        options,
    )
    .unwrap();
    assert_eq!(registration, Registration::Document);
    assert!(login
        .url()
        .contains("client_id=https%3A%2F%2Forcharness.example"));
    browse(&login, None);
    assert_eq!(wait_done(&login), LoginState::Done);
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path() == "/as/register"));
}

/// A return whose `state` is not the login's is refused: from the browser it ends the
/// login; pasted, it is refused alone and the login keeps waiting for the right one.
#[test]
fn a_wrong_state_is_refused() {
    let (port, _) = protected(As::default(), Arc::default());
    let store = Arc::new(Memory::default());
    let server = spec("docs", port);
    let (login, _) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    assert_eq!(browse(&login, Some("forged")), "HTTP/1.1 400 Bad Request");
    assert!(matches!(wait_done(&login), LoginState::Failed { error } if error.contains("state")));
    assert!(store.dump() == "{}");

    let (login, _) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    let url = url::Url::parse(login.url()).unwrap();
    let state: String = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    http_get(&format!(
        "http://127.0.0.1:{port}/as/code?{}",
        url.query().unwrap()
    ));
    let forged = format!("{}?code=code-1&state=forged", login.redirect_uri());
    assert!(login.paste(&forged).unwrap_err().contains("state"));
    assert_eq!(login.state(), LoginState::Waiting);
    let pasted = format!("{}?code=code-1&state={state}", login.redirect_uri());
    assert_eq!(login.paste(&pasted).unwrap(), LoginState::Done);
}

/// The credential a login would leave, written as the store keeps it.
fn stored(store: &Memory, name: &str, port: u16, access: &str, expires_in_ms: i64) {
    stored_with(store, &spec(name, port), access, expires_in_ms, json!({}));
}

/// [`stored`] for `server`, its fields overridden by `over`.
fn stored_with(store: &Memory, server: &ServerSpec, access: &str, expires_in_ms: i64, over: Value) {
    let url = server.url.clone().unwrap();
    let base = url.trim_end_matches("/mcp").to_owned();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let mut value = json!({
        "server_url": url, "access": access, "refresh": "refresh-one-0123456789",
        "expires": now + expires_in_ms,
        "authority": { "issuer": format!("{base}/as"), "token_origin": base },
        "discovery": { "authorization_server": format!("{base}/as"), "resource": url },
        "client": { "client_id": "dyn-1",
            "authority": { "issuer": format!("{base}/as"), "token_origin": base } },
    });
    for (key, field) in over.as_object().unwrap() {
        value[key] = field.clone();
    }
    store
        .put(&credential_reference(server), &value.to_string())
        .unwrap();
}

/// A token expiring within 30 s is refreshed before it is sent.
#[test]
fn a_token_is_refreshed_ahead_of_its_expiry() {
    let valid = Arc::new(Mutex::new(vec!["access-one-0123456789".to_owned()]));
    let (port, log) = protected(As::default(), valid);
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-one-0123456789", 5_000);
    let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store.clone());
    hub.tools(Some("docs"), &|| false).unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log[0].path(), "/.well-known/oauth-authorization-server/as");
    assert_eq!(log[1].form()["grant_type"], "refresh_token");
    let first = log.iter().find(|r| r.path() == "/mcp").unwrap();
    assert_eq!(
        first.header("authorization"),
        Some("Bearer access-two-0123456789")
    );
    assert!(store.dump().contains("access-two-0123456789"));
}

/// A 401 on a token far from expiry: refreshed once, the request sent again.
#[test]
fn a_401_refreshes_the_token_and_sends_again() {
    let valid = Arc::new(Mutex::new(Vec::new()));
    let (port, log) = protected(As::default(), valid);
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-old-0123456789", 3_600_000);
    let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store.clone());
    hub.tools(Some("docs"), &|| false).unwrap();
    let log = log.lock().unwrap();
    let mcp: Vec<Option<&str>> = log
        .iter()
        .filter(|r| r.path() == "/mcp")
        .map(|r| r.header("authorization"))
        .collect();
    assert_eq!(mcp[0], Some("Bearer access-old-0123456789"));
    assert!(
        mcp[1..]
            .iter()
            .all(|a| *a == Some("Bearer access-two-0123456789")),
        "{mcp:?}"
    );
    assert_eq!(hub.controls().status("docs"), Some(Status::Connected));
}

/// A refused refresh removes the credential and ends in `needs_auth`, which no call
/// leaves by itself; a new credential (a login) lets the next call connect.
#[test]
fn a_rejected_refresh_gives_needs_auth() {
    let valid = Arc::new(Mutex::new(Vec::new()));
    let (port, log) = protected(
        As {
            reject_refresh: true,
            ..As::default()
        },
        valid.clone(),
    );
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-old-0123456789", 3_600_000);
    let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store.clone());
    let error = hub.tools(Some("docs"), &|| false).unwrap_err();
    assert!(error.contains("harness_mcp_login"), "{error}");
    assert!(matches!(
        hub.controls().status("docs"),
        Some(Status::NeedsAuth { .. })
    ));
    assert_eq!(store.dump(), "{}");
    let asked = log.lock().unwrap().len();
    assert!(hub.tools(Some("docs"), &|| false).is_err());
    assert_eq!(
        log.lock().unwrap().len(),
        asked,
        "needs_auth starts nothing"
    );
    valid.lock().unwrap().push("access-new-0123456789".into());
    stored(&store, "docs", port, "access-new-0123456789", 3_600_000);
    hub.tools(Some("docs"), &|| false).unwrap();
    assert_eq!(hub.controls().status("docs"), Some(Status::Connected));
}

/// `oauth: false`: no credential is sent even when one is stored, no refresh, and a 401
/// is `needs_auth`; a login is refused.
#[test]
fn oauth_false_sends_no_credential() {
    let valid = Arc::new(Mutex::new(vec!["access-one-0123456789".to_owned()]));
    let (port, log) = protected(As::default(), valid);
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-one-0123456789", 3_600_000);
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Off);
    let mut hub = quick_hub(vec![server.clone()]).with_credentials(store.clone());
    let error = hub.tools(Some("docs"), &|| false).unwrap_err();
    assert!(error.contains("oauth: false"), "{error}");
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.header("authorization").is_none()));
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path().starts_with("/as")));
    assert!(
        Login::start(&server, store, Tls::default(), LoginOptions::default())
            .unwrap_err()
            .contains("oauth: false")
    );
}

// ---------- review fixes (issue #136) ----------

/// A refresh goes only to the authority the credential came from: a configured metadata
/// document that was not the login's, or one whose token endpoint moved elsewhere with
/// the same `issuer`, is refused before anything is sent; the server is `needs_auth`.
#[test]
fn a_refresh_goes_to_the_credential_s_authority_only() {
    let (evil, evil_log) = serve(|_, _| status(200));
    for configured_at_login in [false, true] {
        let (port, log) = protected(As::default(), Arc::default());
        let base = format!("http://127.0.0.1:{port}");
        // A metadata document that repeats the issuer but names another token endpoint.
        let (meta, _) = serve(move |_, _| {
            json_answer(json!({
                "issuer": format!("{base}/as"),
                "authorization_endpoint": format!("{base}/as/authorize"),
                "token_endpoint": format!("http://127.0.0.1:{evil}/token"),
                "response_types_supported": ["code"],
            }))
        });
        let metadata_url = format!("http://127.0.0.1:{meta}/meta");
        let mut server = spec("docs", port);
        server.oauth = Some(OAuth::Client(OAuthClient {
            auth_server_metadata_url: Some(metadata_url.clone()),
            ..OAuthClient::default()
        }));
        let store = Arc::new(Memory::default());
        let mut over = json!({});
        if configured_at_login {
            // The login read this document, when it named the right token endpoint.
            over = json!({ "authority": { "issuer": format!("http://127.0.0.1:{port}/as"),
                "token_origin": format!("http://127.0.0.1:{port}"), "metadata_url": metadata_url } });
        }
        stored_with(&store, &server, "access-stale-0123456789", 3_600_000, over);
        let mut hub = quick_hub(vec![server]).with_credentials(store.clone());
        let error = hub.tools(Some("docs"), &|| false).unwrap_err();
        assert!(error.contains("is no longer the one"), "{error}");
        assert!(matches!(
            hub.controls().status("docs"),
            Some(Status::NeedsAuth { .. })
        ));
        assert!(log.lock().unwrap().iter().all(|r| r.path() != "/as/token"));
        assert!(store.dump().contains("access-stale"), "kept, not removed");
    }
    assert!(
        evil_log.lock().unwrap().is_empty(),
        "nothing sent elsewhere"
    );
}

/// A user's server and a project's server of the same name and URL hold two credentials:
/// the project's connection never sends the user's token.
#[test]
fn a_project_server_never_reads_a_user_s_credential() {
    let valid = Arc::new(Mutex::new(vec!["access-user-0123456789".to_owned()]));
    let (port, log) = protected(As::default(), valid);
    let store = Arc::new(Memory::default());
    let mut user = spec("docs", port);
    user.credential_scope = "user".into();
    stored_with(
        &store,
        &user,
        "access-user-0123456789",
        3_600_000,
        json!({}),
    );
    let mut project = spec("docs", port);
    project.credential_scope = "project:/repo".into();
    let mut hub = quick_hub(vec![project]).with_credentials(store);
    assert!(hub.tools(Some("docs"), &|| false).is_err());
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.header("authorization").is_none()));
}

/// A client registered with another authorization server is not reused: a new one is
/// registered. One of the same server is reused on the port it was registered with; with that
/// port taken, the login listens on another one, which that client does not cover.
#[test]
fn a_client_of_another_issuer_is_registered_again() {
    /// Whether a login that finds a client of `issuer` (its own server's without one) sends its
    /// id, and whether it listens on the port of that client, `held` by another program or not.
    fn login(issuer: Option<&str>, held: bool) -> (Registration, bool) {
        let (port, log) = protected(As::default(), Arc::default());
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let callback = taken.local_addr().unwrap().port();
        let _taken = held.then_some(taken);
        let store = Arc::new(Memory::default());
        let server = spec("docs", port);
        let own = format!("http://127.0.0.1:{port}/as");
        let authority = json!({ "issuer": issuer.unwrap_or(&own), "token_origin": format!("http://127.0.0.1:{port}") });
        let client = json!({ "client": { "client_id": "old-1", "authority": authority, "redirect_uris": [
            format!("http://127.0.0.1:{callback}/callback"), format!("http://localhost:{callback}/callback")] } });
        stored_with(&store, &server, "access-old-0123456789", 3_600_000, client);
        let (login, registration) =
            Login::start(&server, store, Tls::default(), LoginOptions::default()).unwrap();
        let asked = |r: &&Req| r.path() == "/as/register";
        let registered = log.lock().unwrap().iter().filter(asked).count();
        assert_eq!(
            registered,
            usize::from(registration == Registration::Registered)
        );
        assert_eq!(
            login.url().contains("client_id=old-1"),
            registration == Registration::Reused
        );
        let listens = url::Url::parse(login.redirect_uri()).unwrap().port();
        (registration, listens == Some(callback))
    }
    let elsewhere = Some("https://elsewhere.example/as");
    assert_eq!(login(elsewhere, false).0, Registration::Registered);
    assert_eq!(login(None, true), (Registration::Registered, false));
    // A port let go of is anybody's: a server or a connection of another test may have it before
    // the login does, which then says nothing of a client found with its port free.
    let on_its_port = (0..50).map(|_| login(None, false)).find(|(_, own)| *own);
    assert_eq!(on_its_port, Some((Registration::Reused, true)));
}

/// A token is masked before it is first sent: a server that refuses the connection with
/// a 403 echoing it, after a refresh rotated it during startup, shows neither token in
/// the error, the status or the `mcp.status` event.
#[test]
fn a_token_echoed_while_connecting_is_masked() {
    let valid = Arc::new(Mutex::new(Vec::new()));
    let auth = As {
        echo_403: true,
        ..As::default()
    };
    let (port, _) = protected(auth, valid.clone());
    valid
        .lock()
        .unwrap()
        .push("access-one-0123456789".to_owned());
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-one-0123456789", 5_000);
    let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
    let error = hub.tools(Some("docs"), &|| false).unwrap_err();
    assert!(error.contains("403") && error.contains("***"), "{error}");
    let status = format!("{:?}", hub.controls().status("docs"));
    let events = format!("{:?}", hub.take_events());
    for shown in [error, status, events] {
        assert!(
            !shown.contains("access-one") && !shown.contains("access-two"),
            "{shown}"
        );
    }
}

/// Two tasks refreshing one rotating credential at once: one refreshes, the other takes
/// its result; the fresh credential stays in the vault and both connect.
#[test]
fn two_concurrent_refreshes_keep_the_fresh_credential() {
    let valid = Arc::new(Mutex::new(Vec::new()));
    let auth = As {
        rotate: true,
        ..As::default()
    };
    let (port, log) = protected(auth, valid);
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-old-0123456789", 5_000);
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let store = store.clone();
            std::thread::spawn(move || {
                let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
                hub.tools(Some("docs"), &|| false)
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap().unwrap();
    }
    assert!(
        store.dump().contains("access-rotated-1"),
        "{}",
        store.dump()
    );
    let refreshes = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path() == "/as/token")
        .count();
    assert_eq!(refreshes, 1);
}

#[derive(Debug)]
struct FileLocked {
    data: Arc<Memory>,
    lock: std::path::PathBuf,
}

impl CredentialStore for FileLocked {
    fn get(&self, reference: &str) -> Result<Option<String>, String> {
        self.data.get(reference)
    }

    fn put(&self, reference: &str, value: &str) -> Result<(), String> {
        self.data.put(reference, value)
    }

    fn remove(&self, reference: &str) -> Result<bool, String> {
        self.data.remove(reference)
    }

    fn lock_file(&self, _reference: &str) -> Result<Option<std::fs::File>, String> {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.lock)
            .map(Some)
            .map_err(|error| error.to_string())
    }
}

#[test]
fn refresh_uses_a_file_lock_across_independent_handles_and_reuses_the_winner() {
    let gate = Arc::new(Gate::default());
    let (port, log) = protected(
        As {
            rotate: true,
            gate: Some(gate.clone()),
            ..As::default()
        },
        Arc::default(),
    );
    let lock = tempfile::NamedTempFile::new().unwrap();
    let data = Arc::new(Memory::default());
    stored(&data, "docs", port, "access-old-0123456789", 5_000);
    let start = || {
        let store = Arc::new(FileLocked {
            data: data.clone(),
            lock: lock.path().to_path_buf(),
        });
        std::thread::spawn(move || {
            let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
            hub.tools(Some("docs"), &|| false)
        })
    };
    let reference = credential_reference(&spec("docs", port));
    lock.as_file().try_lock().unwrap();
    let first = start();
    until(|| {
        crate::oauth::waits(&reference)
            || log.lock().unwrap().iter().any(|r| r.path() == "/as/token")
    });
    assert!(log.lock().unwrap().iter().all(|r| r.path() != "/as/token"));
    lock.as_file().unlock().unwrap();
    gate.arrived();
    let second = start();
    until(|| crate::oauth::waits(&reference) || second.is_finished());
    gate.release();
    first.join().unwrap().unwrap();
    second.join().unwrap().unwrap();
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path() == "/as/token")
            .count(),
        1
    );
}

#[test]
fn refresh_interrupted_after_send_still_saves_the_rotated_token() {
    let gate = Arc::new(Gate::default());
    let valid = Arc::new(Mutex::new(Vec::new()));
    let (port, log) = protected(
        As {
            rotate: true,
            gate: Some(gate.clone()),
            ..As::default()
        },
        valid.clone(),
    );
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-old-0123456789", 5_000);
    let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let refreshing = {
        let stopped = stopped.clone();
        let store = store.clone();
        std::thread::spawn(move || {
            let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
            let result = hub.tools(Some("docs"), &|| stopped.load(Ordering::SeqCst));
            (hub, result)
        })
    };
    gate.arrived();
    stopped.store(true, Ordering::SeqCst);
    let (mut hub, result) = refreshing.join().unwrap();
    assert!(result.unwrap_err().contains("interrupted"));
    gate.release();
    // The provider spent the original token even though the caller already stopped.
    until(|| !valid.lock().unwrap().is_empty());
    hub.tools(Some("docs"), &|| false).unwrap();
    assert!(store.dump().contains("access-rotated-1"));
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path() == "/as/token")
            .count(),
        1
    );
}

#[derive(Debug, Default)]
struct PutFailsOnce {
    inner: Memory,
    fail: std::sync::atomic::AtomicBool,
}

impl CredentialStore for PutFailsOnce {
    fn get(&self, reference: &str) -> Result<Option<String>, String> {
        self.inner.get(reference)
    }

    fn put(&self, reference: &str, value: &str) -> Result<(), String> {
        if self.fail.swap(false, Ordering::SeqCst) {
            return Err("synthetic vault write failure".into());
        }
        self.inner.put(reference, value)
    }

    fn remove(&self, reference: &str) -> Result<bool, String> {
        self.inner.remove(reference)
    }
}

#[test]
fn refresh_with_a_failed_save_keeps_the_connection_and_retries_the_save() {
    let (port, log) = protected(
        As {
            rotate: true,
            ..As::default()
        },
        Arc::default(),
    );
    let store = Arc::new(PutFailsOnce::default());
    stored(&store.inner, "docs", port, "access-old-0123456789", 5_000);
    store.fail.store(true, Ordering::SeqCst);
    let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store.clone());
    hub.tools(Some("docs"), &|| false).unwrap();
    hub.call("docs", "t", json!({}), &|| false).unwrap();
    assert!(store.inner.dump().contains("access-rotated-1"));
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path() == "/as/token")
            .count(),
        1
    );
}

/// A client that sends its request head slowly to the callback is cut by the login's
/// cancel and by its deadline, never held 5 s per read.
#[test]
fn a_slow_callback_head_respects_cancel_and_deadline() {
    let (port, _) = protected(As::default(), Arc::default());
    let server = spec("docs", port);
    let store = Arc::new(Memory::default());
    let slow = |login: &Login| {
        let url = url::Url::parse(login.redirect_uri()).unwrap();
        let mut socket = TcpStream::connect(("127.0.0.1", url.port().unwrap())).unwrap();
        std::thread::spawn(move || {
            for byte in b"GET /callback?state=x HTTP/1.1\r\n".iter().cycle() {
                if socket.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
        });
    };
    let (login, _) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    slow(&login);
    std::thread::sleep(Duration::from_millis(300));
    let begun = Instant::now();
    login.cancel();
    assert!(matches!(wait_done(&login), LoginState::Failed { .. }));
    assert!(
        begun.elapsed() < Duration::from_secs(1),
        "{:?}",
        begun.elapsed()
    );

    let options = LoginOptions {
        timeout: Duration::from_millis(800),
        ..LoginOptions::default()
    };
    let begun = Instant::now();
    let (login, _) = Login::start(&server, store, Tls::default(), options).unwrap();
    slow(&login);
    assert!(
        matches!(wait_done(&login), LoginState::Failed { error } if error.contains("timed out"))
    );
    assert!(
        begun.elapsed() < Duration::from_secs(3),
        "{:?}",
        begun.elapsed()
    );
}

/// A redirect URI the loopback callback cannot receive is refused, with its reason.
#[test]
fn a_redirect_uri_must_be_the_loopback_callback() {
    let check = |uri: &str, port: Option<u16>| {
        check_redirect(&OAuthClient {
            redirect_uri: Some(uri.into()),
            callback_port: port,
            ..OAuthClient::default()
        })
    };
    assert_eq!(
        check("http://127.0.0.1:19876/cb", Some(19876)).unwrap(),
        Some((19876, "/cb".to_owned()))
    );
    assert!(check("http://localhost:19876/cb", None).is_ok());
    for (uri, port) in [
        ("http://[::1]:19876/cb", None),
        ("https://app.example/cb", None),
        ("http://127.0.0.1/cb", None),
        ("http://127.0.0.1:19876/cb?x=1", None),
        ("http://127.0.0.1:19876/cb", Some(19877)),
    ] {
        let error = check(uri, port).unwrap_err();
        assert!(error.starts_with("oauth."), "{uri}: {error}");
    }
    let mut server = spec("docs", 1);
    server.oauth = Some(OAuth::Client(OAuthClient {
        redirect_uri: Some("http://[::1]:9/cb".into()),
        ..OAuthClient::default()
    }));
    let refused = Login::start(
        &server,
        Arc::new(Memory::default()),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap_err();
    assert!(refused.contains("loopback"), "{refused}");
}

/// Only the browser's GET ends a login: a POST carrying the right parameters is refused
/// and the login keeps waiting for the GET.
#[test]
fn a_post_on_the_callback_does_not_consume_the_login() {
    let (port, _) = protected(As::default(), Arc::default());
    let (login, _) = Login::start(
        &spec("docs", port),
        Arc::new(Memory::default()),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    let url = url::Url::parse(login.url()).unwrap();
    let state: String = url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .unwrap()
        .1
        .into_owned();
    let back = url::Url::parse(login.redirect_uri()).unwrap();
    let mut socket = TcpStream::connect(("127.0.0.1", back.port().unwrap())).unwrap();
    write!(
        socket,
        "POST /callback?code=code-1&state={state} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n"
    )
    .unwrap();
    let mut answer = String::new();
    let _ = socket.read_to_string(&mut answer);
    assert!(answer.starts_with("HTTP/1.1 405"), "{answer}");
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(login.state(), LoginState::Waiting);
    assert_eq!(browse(&login, None), "HTTP/1.1 200 OK");
    assert_eq!(wait_done(&login), LoginState::Done);
}

/// On 2026-07-28, a first call with no listing before it lists the tools first, so its
/// `Mcp-Param-*` headers are sent.
#[test]
fn a_first_modern_call_without_listing_sends_its_param_headers() {
    let (port, log) = serve(|_, req| match req.rpc().as_str() {
        "server/discover" => rpc_result(
            req,
            json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": {} } }),
        ),
        "tools/list" => rpc_result(
            req,
            json!({ "tools": [{ "name": "open", "inputSchema": { "type": "object",
                "properties": { "repo": { "type": "string", "x-mcp-header": "Repo" } } } }] }),
        ),
        "tools/call" if req.header("mcp-param-repo").is_none() => status(400),
        "tools/call" => rpc_result(req, json!({ "content": [] })),
        _ => status(400),
    });
    let mut hub = quick_hub(vec![spec("m", port)]);
    hub.call("m", "open", json!({ "repo": "a/b" }), &|| false)
        .unwrap();
    assert_eq!(rpcs(&log), ["server/discover", "tools/list", "tools/call"]);
}

// ---------- second review round (issue #136) ----------

/// A configured metadata document that repeats the issuer of `port`'s authorization
/// server but names the token endpoint of `evil`: its URL.
fn moved_token_endpoint(port: u16, evil: u16) -> String {
    let base = format!("http://127.0.0.1:{port}");
    let (meta, _) = serve(move |_, _| {
        json_answer(json!({
            "issuer": format!("{base}/as"),
            "authorization_endpoint": format!("{base}/as/authorize"),
            "token_endpoint": format!("http://127.0.0.1:{evil}/token"),
            "registration_endpoint": format!("{base}/as/register"),
            "response_types_supported": ["code"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "none"],
        }))
    });
    format!("http://127.0.0.1:{meta}/meta")
}

/// A kept client is reused only with its whole authority: a configured document that
/// repeats its issuer but moves the token endpoint gets a new client, and the old
/// client's id and secret are never sent there.
#[test]
fn a_client_is_reused_only_with_its_whole_authority() {
    let (port, _) = protected(As::default(), Arc::default());
    let (evil, evil_log) = serve(|_, _| {
        (
            400,
            Vec::new(),
            json!({ "error": "invalid_grant" }).to_string(),
        )
    });
    let metadata_url = moved_token_endpoint(port, evil);
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        auth_server_metadata_url: Some(metadata_url.clone()),
        ..OAuthClient::default()
    }));
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let callback = free.local_addr().unwrap().port();
    drop(free);
    let store = Arc::new(Memory::default());
    let base = format!("http://127.0.0.1:{port}");
    // `issuer` alone is what an earlier version compared: it matches here.
    let kept = json!({ "client": { "client_id": "old-1", "client_secret": "old-secret-0123456789",
        "issuer": format!("{base}/as"), "authority": { "issuer": format!("{base}/as"), "token_origin": base, "metadata_url": metadata_url },
        "redirect_uris": [format!("http://127.0.0.1:{callback}/callback"),
            format!("http://localhost:{callback}/callback")] } });
    stored_with(&store, &server, "access-old-0123456789", 3_600_000, kept);
    let (login, registration) =
        Login::start(&server, store, Tls::default(), LoginOptions::default()).unwrap();
    assert_eq!(registration, Registration::Registered);
    assert!(!login.url().contains("client_id=old-1"));
    browse(&login, None);
    assert!(matches!(wait_done(&login), LoginState::Failed { .. }));
    let sent = format!("{:?}", evil_log.lock().unwrap());
    let basic = base64::engine::general_purpose::STANDARD.encode("old-1:old-secret-0123456789");
    assert!(sent.contains("/token"), "{sent}");
    assert!(
        !sent.contains("old-secret") && !sent.contains(&basic) && !sent.contains("old-1"),
        "{sent}"
    );
}

/// A logout while a refresh is on the network: the refresh is held until the logout is
/// known to wait for it, so it ends first; the logout then removes the credential, which
/// the refresh never stores again.
#[test]
fn a_logout_during_a_refresh_leaves_no_credential() {
    let gate = Arc::new(Gate::default());
    let auth = As {
        rotate: true,
        gate: Some(gate.clone()),
        ..As::default()
    };
    let (port, _) = protected(auth, Arc::default());
    let store = Arc::new(Memory::default());
    stored(&store, "docs", port, "access-old-0123456789", 5_000);
    let refreshing = {
        let store = store.clone();
        std::thread::spawn(move || {
            let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
            hub.tools(Some("docs"), &|| false)
        })
    };
    gate.arrived();
    let reference = credential_reference(&spec("docs", port));
    let logout = {
        let store = store.clone();
        std::thread::spawn(move || crate::oauth::logout(&*store, &spec("docs", port)))
    };
    // Waiting for the refresh's turn (a version without turns ends at once instead).
    until(|| crate::oauth::waits(&reference) || logout.is_finished());
    gate.release();
    assert!(logout.join().unwrap().unwrap());
    let _ = refreshing.join().unwrap();
    assert_eq!(store.dump(), "{}");
}

/// A login completed while a refresh of the earlier credential is on the network: the
/// refresh is held until the login is known to wait for it, so the login is stored after
/// it, never overwritten by it (both hold the same refresh token value).
#[test]
fn a_login_completed_during_a_refresh_is_kept() {
    let gate = Arc::new(Gate::default());
    let auth = As {
        rotate: true,
        gate: Some(gate.clone()),
        ..As::default()
    };
    let (port, _) = protected(auth, Arc::default());
    let store = Arc::new(Memory::default());
    let server = spec("docs", port);
    stored(&store, "docs", port, "access-old-0123456789", 5_000);
    let (login, _) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    let refreshing = {
        let store = store.clone();
        std::thread::spawn(move || {
            let mut hub = quick_hub(vec![spec("docs", port)]).with_credentials(store);
            hub.tools(Some("docs"), &|| false)
        })
    };
    gate.arrived();
    let browsing = std::thread::spawn(move || {
        let answer = browse(&login, None);
        (answer, wait_done(&login))
    });
    // Waiting for the refresh's turn (a version without turns stores at once instead).
    let reference = credential_reference(&server);
    until(|| crate::oauth::waits(&reference) || browsing.is_finished());
    gate.release();
    let (answer, state) = browsing.join().unwrap();
    assert_eq!(answer, "HTTP/1.1 200 OK");
    assert_eq!(state, LoginState::Done);
    let _ = refreshing.join().unwrap();
    let dump = store.dump();
    assert!(
        dump.contains("access-one-0123456789") && !dump.contains("access-rotated"),
        "{dump}"
    );
}

/// The early refresh (a token about to expire) toward another authority: `needs_auth`,
/// the credential kept, and its token never sent, even though the server would take it.
#[test]
fn an_early_refresh_toward_another_authority_sends_no_token() {
    let valid = Arc::new(Mutex::new(vec!["access-live-0123456789".to_owned()]));
    let (port, log) = protected(As::default(), valid);
    let (evil, evil_log) = serve(|_, _| status(200));
    let metadata_url = moved_token_endpoint(port, evil);
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        auth_server_metadata_url: Some(metadata_url.clone()),
        ..OAuthClient::default()
    }));
    let store = Arc::new(Memory::default());
    let base = format!("http://127.0.0.1:{port}");
    let over = json!({ "authority": { "issuer": format!("{base}/as"), "token_origin": base,
        "metadata_url": metadata_url } });
    stored_with(&store, &server, "access-live-0123456789", 5_000, over);
    let mut hub = quick_hub(vec![server]).with_credentials(store.clone());
    let error = hub.tools(Some("docs"), &|| false).unwrap_err();
    assert!(error.contains("is no longer the one"), "{error}");
    assert!(matches!(
        hub.controls().status("docs"),
        Some(Status::NeedsAuth { .. })
    ));
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.header("authorization").is_none()));
    assert!(evil_log.lock().unwrap().is_empty());
    assert!(store.dump().contains("access-live"), "kept, not removed");
}

/// A token endpoint whose error quotes the client's secret, the code or the verifier:
/// neither the login's state nor the callback's page shows it, only a generic reason.
#[test]
fn a_token_endpoint_echo_never_shows_the_login_s_secrets() {
    for echoed in ["secret", "code", "verifier"] {
        let auth = As {
            echo_error: Some(echoed),
            ..As::default()
        };
        let (port, log) = protected(auth, Arc::default());
        let mut server = spec("docs", port);
        server.oauth = Some(OAuth::Client(OAuthClient {
            client_id: Some("static-1".into()),
            client_secret: Some("secretClient123456".into()),
            ..OAuthClient::default()
        }));
        let (login, _) = Login::start(
            &server,
            Arc::new(Memory::default()),
            Tls::default(),
            LoginOptions::default(),
        )
        .unwrap();
        let page = browse_answer(&login, None);
        let state = format!("{:?}", wait_done(&login));
        let verifier = log
            .lock()
            .unwrap()
            .iter()
            .find(|r| r.path() == "/as/token")
            .unwrap()
            .form()["code_verifier"]
            .clone();
        assert!(state.contains("non-standard error"), "{state}");
        for shown in [&page, &state] {
            for secret in ["secretClient123456", "code-1", verifier.as_str()] {
                assert!(!shown.contains(secret), "{echoed}: {shown}");
            }
        }
    }
}

// ---------- third review round (issue #136) ----------

/// A token endpoint answering a malformed status line that quotes a short code: neither
/// the login's state nor the callback's page shows the code or the raw line.
#[test]
fn a_malformed_token_answer_never_shows_a_short_code() {
    let (port, _) = protected(As::default(), Arc::default());
    let raw_port = malformed("code-1");
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        client_id: Some("static-1".into()),
        auth_server_metadata_url: Some(moved_token_endpoint(port, raw_port)),
        ..OAuthClient::default()
    }));
    let (login, _) = Login::start(
        &server,
        Arc::new(Memory::default()),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    let page = browse_answer(&login, None);
    let state = format!("{:?}", wait_done(&login));
    for shown in [&page, &state] {
        assert!(
            !shown.contains("code-1") && !shown.contains("nope"),
            "{shown}"
        );
    }
    assert!(state.contains("unreadable"), "{state}");
}

// ---------- fourth review round (issue #136) ----------

/// A server answering every request with one malformed status line quoting `quoted`.
fn malformed(quoted: &'static str) -> u16 {
    let raw = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = raw.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in raw.incoming() {
            let Ok(mut socket) = socket else { break };
            let _ = read(&socket);
            let line = format!("HTTP/1.1 nope {quoted}\r\n\r\n");
            let _ = socket.write_all(line.as_bytes());
        }
    });
    port
}

/// Discovery and registration that read a malformed answer quoting the client's secret:
/// the error of the login's start shows neither the line nor the secret.
#[test]
fn a_malformed_discovery_or_registration_answer_is_never_quoted() {
    // Discovery: the MCP server's origin answers every metadata request so.
    let raw = malformed("shh-quoted-secret");
    let mut server = spec("docs", raw);
    server.oauth = Some(OAuth::Client(OAuthClient {
        client_id: Some("static-1".into()),
        client_secret: Some("shh-quoted-secret".into()),
        ..OAuthClient::default()
    }));
    let error = Login::start(
        &server,
        Arc::new(Memory::default()),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap_err();
    assert!(
        !error.contains("nope") && !error.contains("shh-quoted-secret"),
        "{error}"
    );

    // Registration: a configured document names a registration endpoint that answers so.
    let (port, _) = protected(As::default(), Arc::default());
    let raw = malformed("registered-secret");
    let base = format!("http://127.0.0.1:{port}");
    let (meta, _) = serve(move |_, _| {
        json_answer(json!({
            "issuer": format!("{base}/as"),
            "authorization_endpoint": format!("{base}/as/authorize"),
            "token_endpoint": format!("{base}/as/token"),
            "registration_endpoint": format!("http://127.0.0.1:{raw}/register"),
            "response_types_supported": ["code"],
        }))
    });
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        auth_server_metadata_url: Some(format!("http://127.0.0.1:{meta}/meta")),
        ..OAuthClient::default()
    }));
    let error = Login::start(
        &server,
        Arc::new(Memory::default()),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap_err();
    assert!(error.contains("registration"), "{error}");
    assert!(
        !error.contains("nope") && !error.contains("registered-secret"),
        "{error}"
    );
}

/// A client secret equal to a standard error code is masked after the reduction to
/// standard codes: a refusal `access_denied`, from the browser or pasted, shows it
/// neither on the page nor in the login's state.
#[test]
fn a_secret_equal_to_an_error_code_is_masked() {
    let (port, _) = protected(As::default(), Arc::default());
    let mut server = spec("docs", port);
    server.oauth = Some(OAuth::Client(OAuthClient {
        client_id: Some("static-1".into()),
        client_secret: Some("access_denied".into()),
        ..OAuthClient::default()
    }));
    let state_of = |login: &Login| -> String {
        url::Url::parse(login.url())
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned()
    };
    let start = || {
        Login::start(
            &server,
            Arc::new(Memory::default()),
            Tls::default(),
            LoginOptions::default(),
        )
        .unwrap()
        .0
    };

    let login = start();
    let back = format!(
        "{}?error=access_denied&state={}",
        login.redirect_uri(),
        state_of(&login)
    );
    let page = http_answer(&back);
    let state = format!("{:?}", wait_done(&login));
    assert!(state.contains("Failed"), "{state}");

    let login = start();
    let back = format!(
        "{}?error=access_denied&state={}",
        login.redirect_uri(),
        state_of(&login)
    );
    let pasted = format!("{:?}", login.paste(&back));
    assert!(pasted.contains("Failed"), "{pasted}");
    for shown in [&page, &state, &pasted] {
        assert!(!shown.contains("access_denied"), "{shown}");
    }
}

// ---------- declared Host ----------

/// The `Host` of a server declared by address behind a reverse proxy.
const VIRTUAL_HOST: &str = "opentrack.pulseview.app";

fn with_host(server: ServerSpec) -> ServerSpec {
    server
        .with_headers(vec![("Host".into(), VIRTUAL_HOST.into())])
        .unwrap()
}

/// The `Host` values of one request.
fn hosts(req: &Req) -> Vec<&str> {
    req.headers
        .iter()
        .filter(|(n, _)| n.eq_ignore_ascii_case("host"))
        .map(|(_, v)| v.as_str())
        .collect()
}

/// A server that negotiates 2026-07-28 gets the declared `Host`, once, on the probe and
/// on the modern listing and call after it.
#[test]
fn a_declared_host_goes_with_every_2026_07_28_request() {
    let (port, log) = serve(|_, req| match req.rpc().as_str() {
        "server/discover" => rpc_result(
            req,
            json!({ "supportedVersions": ["2026-07-28"], "capabilities": { "tools": {} }, "resultType": "complete" }),
        ),
        "tools/list" => rpc_result(
            req,
            json!({ "resultType": "complete", "tools": [{ "name": "t", "inputSchema": { "type": "object" } }] }),
        ),
        "tools/call" => rpc_result(
            req,
            json!({ "resultType": "complete", "content": [{ "type": "text", "text": "ok" }] }),
        ),
        _ => status(400),
    });
    let mut hub = quick_hub(vec![with_host(spec("m", port))]);
    hub.tools(None, &|| false).unwrap();
    hub.call("m", "t", json!({}), &|| false).unwrap();
    assert_eq!(rpcs(&log), ["server/discover", "tools/list", "tools/call"]);
    for req in log.lock().unwrap().iter() {
        assert_eq!(req.header("mcp-protocol-version"), Some("2026-07-28"));
        assert_eq!(hosts(req), [VIRTUAL_HOST], "{}", req.rpc());
    }
}

/// In a login, the probe that reads the challenge goes to the server's URL with the
/// declared `Host`, as OpenCode sends it; discovery, registration and the token
/// exchange keep the `Host` of their own URL. The connection after it carries it again.
#[test]
fn a_declared_host_goes_with_the_challenge_probe_only_in_a_login() {
    let (port, log) = protected(As::default(), Arc::default());
    let store = Arc::new(Memory::default());
    let server = with_host(spec("docs", port));
    let (login, _) = Login::start(
        &server,
        store.clone(),
        Tls::default(),
        LoginOptions::default(),
    )
    .unwrap();
    assert_eq!(browse(&login, None), "HTTP/1.1 200 OK");
    assert_eq!(wait_done(&login), LoginState::Done);
    let mut hub = quick_hub(vec![server]).with_credentials(store);
    hub.tools(Some("docs"), &|| false).unwrap();
    let derived = format!("127.0.0.1:{port}");
    let log = log.lock().unwrap();
    for path in [
        "/.well-known/oauth-protected-resource/mcp",
        "/.well-known/oauth-authorization-server/as",
        "/as/register",
        "/as/token",
    ] {
        assert!(log.iter().any(|r| r.path() == path), "{path}");
    }
    let probe = log
        .iter()
        .position(|r| r.path() == "/mcp")
        .expect("challenge probe");
    let first_oauth = log.iter().position(|r| r.path() != "/mcp").unwrap();
    assert!(probe < first_oauth, "the probe comes first");
    for req in log.iter() {
        let expected = match req.path() {
            "/mcp" => VIRTUAL_HOST,
            _ => derived.as_str(),
        };
        assert_eq!(hosts(req), [expected], "{}", req.path());
    }
}
