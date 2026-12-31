//! Fake MCP servers: one per transport, over http and https on a local port,
//! and stdio servers written in `sh`.
use super::*;
use rustls::pki_types::PrivateKeyDer;
use rustls::{ServerConfig, ServerConnection, StreamOwned};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

trait Duplex: Read + Write + Send {}
impl<T: Read + Write + Send> Duplex for T {}
type Conn = Box<dyn Duplex>;

/// A certificate authority made for the test, and a server certificate it
/// signed for 127.0.0.1 and localhost. The client trusts this root only.
struct TestCa {
    root: CertificateDer<'static>,
    server: Arc<ServerConfig>,
}

impl TestCa {
    fn new() -> Self {
        use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
        let ca_key = KeyPair::generate().unwrap();
        let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let root = ca.self_signed(&ca_key).unwrap().der().clone();
        let issuer = Issuer::new(ca, ca_key);
        let key = KeyPair::generate().unwrap();
        let leaf = CertificateParams::new(vec!["127.0.0.1".to_string(), "localhost".to_string()])
            .unwrap()
            .signed_by(&key, &issuer)
            .unwrap();
        let provider = crate::tls::provider();
        let server = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone()],
                PrivateKeyDer::try_from(key.serialize_der()).unwrap(),
            )
            .unwrap();
        Self {
            root,
            server: Arc::new(server),
        }
    }

    fn client(&self) -> Tls {
        Tls::trusting(vec![self.root.clone()]).unwrap()
    }
}

/// The connections of `listener`, in TLS when `tls` is given.
fn accept(listener: TcpListener, tls: Option<Arc<ServerConfig>>) -> impl Iterator<Item = Conn> {
    (0..)
        .map_while(move |_| listener.accept().ok())
        .map(move |(socket, _)| -> Conn {
            match &tls {
                Some(config) => Box::new(StreamOwned::new(
                    ServerConnection::new(config.clone()).unwrap(),
                    socket,
                )),
                None => Box::new(socket),
            }
        })
}

/// Request line, headers (lower-case names) and body of one HTTP request.
fn read_request(socket: &mut Conn) -> (String, Vec<(String, String)>, Value) {
    let mut reader = BufReader::new(socket);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        headers.push((name.to_ascii_lowercase(), value.trim().to_string()));
    }
    let length = headers
        .iter()
        .find(|(n, _)| n == "content-length")
        .map_or(0, |(_, v)| v.parse().unwrap());
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
    (line.trim().to_string(), headers, body)
}

fn send(socket: &mut Conn, text: &str) {
    socket.write_all(text.as_bytes()).unwrap();
    socket.flush().unwrap();
}

fn chunk(socket: &mut Conn, text: &str) {
    send(socket, &format!("{:x}\r\n{text}\r\n", text.len()));
}

fn result(id: &Value, method: &str) -> Value {
    let result = match method {
        "initialize" => {
            json!({ "protocolVersion": LEGACY_VERSION, "capabilities": { "tools": {} } })
        }
        "tools/list" => {
            json!({ "tools": [{ "name": "browser_navigate", "inputSchema": { "type": "object" } }] })
        }
        _ => json!({ "content": [{ "type": "text", "text": "navigated" }], "isError": false }),
    };
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

/// An SSE server, in https when `ca` is given: its tools are listed and called,
/// and its ping is answered.
fn sse_round_trip(ca: Option<&TestCa>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let stream: Arc<Mutex<Option<Conn>>> = Arc::default();
    let pinged = Arc::new(Mutex::new(false));
    let (stream2, pinged2) = (stream.clone(), pinged.clone());
    let server = ca.map(|ca| ca.server.clone());
    std::thread::spawn(move || {
        let mut pending_call = None;
        for mut socket in accept(listener, server) {
            let (line, _, body) = read_request(&mut socket);
            if line.starts_with("GET /sse") {
                send(&mut socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
                chunk(&mut socket, "event: endpoint\ndata: /message?s=1\n\n");
                *stream2.lock().unwrap() = Some(socket);
                continue;
            }
            assert!(line.starts_with("POST /message?s=1"), "{line}");
            send(
                &mut socket,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
            );
            let mut guard = stream2.lock().unwrap();
            let events = guard.as_mut().unwrap();
            let reply = match (body.get("method").and_then(Value::as_str), body.get("id")) {
                (Some("tools/call"), Some(id)) => {
                    pending_call = Some(id.clone());
                    json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" })
                }
                (Some(method), Some(id)) => result(id, method),
                (None, Some(id)) if id == "p1" => {
                    *pinged2.lock().unwrap() = true;
                    result(&pending_call.take().unwrap(), "tools/call")
                }
                _ => continue,
            };
            chunk(events, &format!("event: message\ndata: {reply}\n\n"));
        }
    });
    let scheme = if ca.is_some() { "https" } else { "http" };
    let spec = ServerSpec::parse(&format!("browser=sse:{scheme}://127.0.0.1:{port}/sse")).unwrap();
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)));
    if let Some(ca) = ca {
        hub = hub.with_tls(ca.client());
    }
    let tools = hub.tools(None, &|| false).unwrap();
    assert_eq!(tools["browser"][0]["name"], "browser_navigate");
    let called = hub
        .call(
            "browser",
            "browser_navigate",
            json!({ "url": "http://x" }),
            &|| false,
        )
        .unwrap();
    assert_eq!(called["content"][0]["text"], "navigated");
    assert!(*pinged.lock().unwrap());
    assert!(hub
        .call("other", "t", json!({}), &|| false)
        .unwrap_err()
        .contains("unknown MCP server"));
}

#[test]
fn sse_server_tools_are_listed_and_called_and_its_ping_is_answered() {
    sse_round_trip(None);
}

#[test]
fn sse_over_https_checks_the_certificate_against_the_trusted_root() {
    sse_round_trip(Some(&TestCa::new()));
}

/// A streamable HTTP server, in https when `ca` is given: its session is kept
/// and an event-stream answer is read.
fn streamable_round_trip(ca: Option<&TestCa>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let sessions = Arc::new(Mutex::new(Vec::new()));
    let seen = sessions.clone();
    let server = ca.map(|ca| ca.server.clone());
    std::thread::spawn(move || {
        for mut socket in accept(listener, server) {
            let (_, headers, body) = read_request(&mut socket);
            let session = headers
                .iter()
                .find(|(n, _)| n == "mcp-session-id")
                .map(|(_, v)| v.clone());
            let method = body
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            seen.lock().unwrap().push((method.clone(), session));
            let Some(id) = body.get("id") else {
                send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                );
                continue;
            };
            let reply = result(id, &method).to_string();
            if method == "tools/call" {
                let events = format!("event: message\ndata: {reply}\n\n");
                send(
                    &mut socket,
                    &format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n{events}"),
                );
            } else {
                send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nMcp-Session-Id: s-42\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
            }
        }
    });
    let scheme = if ca.is_some() { "https" } else { "http" };
    let spec = ServerSpec::parse(&format!("db=http:{scheme}://127.0.0.1:{port}/mcp")).unwrap();
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)));
    if let Some(ca) = ca {
        hub = hub.with_tls(ca.client());
    }
    let called = hub.call("db", "query", json!({}), &|| false).unwrap();
    assert_eq!(called["content"][0]["text"], "navigated");
    let sessions = sessions.lock().unwrap();
    // `auto` probes first; the session is the one `initialize` answered.
    assert_eq!(sessions[0], ("server/discover".into(), None));
    assert_eq!(sessions[1], ("initialize".into(), None));
    assert!(
        sessions[2..]
            .iter()
            .all(|(_, s)| s.as_deref() == Some("s-42")),
        "{sessions:?}"
    );
}

#[test]
fn streamable_http_keeps_the_session_and_reads_an_event_stream_answer() {
    streamable_round_trip(None);
}

#[test]
fn streamable_http_over_https_checks_the_certificate_against_the_trusted_root() {
    streamable_round_trip(Some(&TestCa::new()));
}

/// A certificate from another authority, or for another name, is refused
/// before any MCP message leaves: there is no way around the check.
#[test]
fn an_https_server_whose_certificate_is_not_trusted_is_refused() {
    let ca = TestCa::new();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(0));
    let (server, count) = (ca.server.clone(), received.clone());
    std::thread::spawn(move || {
        for mut socket in accept(listener, Some(server)) {
            let mut byte = [0u8; 1];
            if socket.read(&mut byte).is_ok_and(|n| n > 0) {
                *count.lock().unwrap() += 1;
            }
        }
    });
    let spec = ServerSpec::parse(&format!("db=http:https://127.0.0.1:{port}/mcp")).unwrap();
    // The system's roots never signed the test authority; nor did another one.
    for tls in [Tls::default(), TestCa::new().client()] {
        let mut hub = Hub::new(vec![spec.clone()], each(Duration::from_secs(5))).with_tls(tls);
        let error = hub.call("db", "query", json!({}), &|| false).unwrap_err();
        assert!(error.to_lowercase().contains("certificate"), "{error}");
    }
    assert_eq!(
        *received.lock().unwrap(),
        0,
        "no request read by the server"
    );
    // A plain http client on the https port gets no MCP answer either.
    let mut hub = Hub::new(vec![spec_http(port)], each(Duration::from_secs(2)));
    assert!(hub.call("db", "query", json!({}), &|| false).is_err());
}

/// The same bound for every phase.
fn each(timeout: Duration) -> Timeouts {
    Timeouts {
        startup: timeout,
        catalog: timeout,
        execution: timeout,
    }
}

fn spec_http(port: u16) -> ServerSpec {
    ServerSpec::parse(&format!("db=http:http://127.0.0.1:{port}/mcp")).unwrap()
}

#[test]
fn the_command_of_a_stdio_server_is_a_json_array() {
    let spec = ServerSpec::parse(r#"fs=stdio:["npx","-y","server one","it's"]"#);
    if cfg!(windows) {
        assert!(spec.unwrap_err().contains("Windows"));
        return;
    }
    let spec = spec.unwrap();
    assert_eq!(spec.transport, TransportKind::Stdio);
    assert_eq!(
        spec.command.as_deref().unwrap(),
        ["npx", "-y", "server one", "it's"]
    );
    assert!(spec.url.is_none());
    let journal = spec.journal();
    assert_eq!(
        journal,
        json!({ "name": "fs", "transport": "stdio", "command": ["npx", "-y", "server one", "it's"] })
    );
    // `stdio+net:` went with the sandbox (08/12/2026): refused as any unknown transport.
    let net = ServerSpec::parse(r#"web=stdio+net:["uvx","mcp-server-fetch"]"#).unwrap_err();
    assert_eq!(net, "--mcp web: unknown transport \"stdio+net\"");
    for bad in [
        "fs=stdio:npx server",
        "fs=stdio:[]",
        r#"fs=stdio:[""]"#,
        r#"fs=stdio:["a",1]"#,
        "fs=stdio:{}",
    ] {
        assert!(ServerSpec::parse(bad).is_err(), "{bad}");
    }
    assert!(ServerSpec::parse("a b=sse:http://h/sse").is_err());
    assert!(ServerSpec::parse("web=ws:https://h/").is_err());
    let http = ServerSpec::parse("web=sse:https://example.com/sse").unwrap();
    assert_eq!(http.url.as_deref(), Some("https://example.com/sse"));
}

/// A stdio MCP server in `sh`: `echo` answers, `ping_me` pings the client
/// first and waits for its answer, `crash` kills the server, `hang` never answers,
/// `refuse` returns a JSON-RPC error.
#[cfg(unix)]
const FAKE_STDIO: &str = r#"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}' ;;
    *'"method":"tools/list"'*) r='{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}' ;;
    *'"name":"crash"'*) echo "crashing on purpose" >&2; exit 3 ;;
    *'"name":"hang"'*) continue ;;
    *'"name":"refuse"'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32000,"message":"refused by the server"}}\n' "$id"
      continue ;;
    *'"name":"ping_me"'*)
      echo 'not json: a stray log line'
      printf '{"jsonrpc":"2.0","id":"p1","method":"ping"}\n'
      IFS= read -r pong
      case "$pong" in *'"id":"p1"'*'"result"'*) r='{"content":[{"type":"text","text":"pinged"}]}' ;; *) exit 4 ;; esac ;;
    *) r='{"content":[{"type":"text","text":"echoed"}]}' ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"#;

/// Runs the command as given: the harness's launcher is tested in
/// orcharness-kernel-core. Counts the processes started.
#[cfg(unix)]
fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only checks that the process is there.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Cut, a server that ignores the end of its input and SIGTERM is gone once it is, not once it is
/// told to stop; the end of its session, which stops it too, changes nothing to that.
#[cfg(unix)]
#[test]
fn a_server_that_is_slow_to_stop_is_not_gone_yet() {
    for closed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pid");
        let script = format!(
            "trap '' TERM; echo $$ > '{}'\n{FAKE_STDIO}\nwhile :; do sleep 0.1; done",
            file.display()
        );
        let (launcher, _) = plain_launcher();
        let mut hub = Hub::new(vec![stdio_spec("slow", &script)], Timeouts::default())
            .with_launcher(launcher);
        hub.tools(Some("slow"), &|| false).unwrap();
        let pid: i32 = std::fs::read_to_string(&file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let weak = hub.controls().downgrade();
        let ending = match closed {
            true => Some(std::thread::spawn(move || drop(hub))),
            false => {
                hub.controls().cut("slow");
                std::mem::forget(hub);
                None
            }
        };
        std::thread::sleep(Duration::from_millis(500));
        assert!(alive(pid));
        let controls = weak.upgrade().expect("its server still runs");
        controls.cut("slow");
        assert!(!controls.gone("slow"), "closed: {closed}");
        let limit = Instant::now() + Duration::from_secs(20);
        while !controls.gone("slow") {
            assert!(Instant::now() < limit);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!alive(pid), "closed: {closed}");
        if let Some(ending) = ending {
            ending.join().unwrap();
        }
    }
}

#[cfg(unix)]
fn plain_launcher() -> (Launcher, Arc<std::sync::atomic::AtomicUsize>) {
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = started.clone();
    let launcher: Launcher = Arc::new(move |spec: &ServerSpec| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let argv = spec.command.clone().unwrap();
        let mut command = std::process::Command::new(&argv[0]);
        command.args(&argv[1..]);
        Ok(command.into())
    });
    (launcher, started)
}

#[cfg(unix)]
fn stdio_spec(name: &str, script: &str) -> ServerSpec {
    ServerSpec::parse(&format!(
        "{name}=stdio:{}",
        json!(["/bin/sh", "-c", script])
    ))
    .unwrap()
}

#[cfg(unix)]
#[test]
fn a_stdio_server_lists_and_calls_tools_and_its_ping_is_answered() {
    let (launcher, started) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", FAKE_STDIO)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher);
    let tools = hub.tools(None, &|| false).unwrap();
    assert_eq!(tools["fake"][0]["name"], "echo");
    let called = hub
        .call("fake", "echo", json!({ "text": "a b" }), &|| false)
        .unwrap();
    assert_eq!(called["content"][0]["text"], "echoed");
    let pinged = hub.call("fake", "ping_me", json!({}), &|| false).unwrap();
    assert_eq!(pinged["content"][0]["text"], "pinged");
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(statuses(&mut hub), ["connected"]);
}

/// A stdio server that announces resources and prompts and gives instructions: one
/// resource, one template, one prompt whose text says whether its optional `style` came.
#[cfg(unix)]
const FULL_STDIO: &str = r##"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{},"prompts":{}},"instructions":"  Read docs://guide first.\n"}' ;;
    *'"method":"tools/list"'*) r='{"tools":[]}' ;;
    *'"method":"resources/list"'*) r='{"resources":[{"uri":"docs://guide","name":"guide","mimeType":"text/markdown"}]}' ;;
    *'"method":"resources/templates/list"'*) r='{"resourceTemplates":[{"uriTemplate":"docs://page/{id}","name":"page"}]}' ;;
    *'"method":"resources/read"'*'"uri":"docs://guide"'*) r='{"contents":[{"uri":"docs://guide","mimeType":"text/markdown","text":"# Guide"}]}' ;;
    *'"method":"prompts/list"'*) r='{"prompts":[{"name":"review code","description":"Review","arguments":[{"name":"topic","required":true},{"name":"style"}]}]}' ;;
    *'"method":"prompts/get"'*'"style":"short"'*) r='{"messages":[{"role":"user","content":{"type":"text","text":"short review"}}]}' ;;
    *'"method":"prompts/get"'*) r='{"messages":[{"role":"user","content":{"type":"text","text":"long review"}},{"role":"user","content":{"type":"resource","resource":{"uri":"docs://guide","text":"# Guide"}}},{"role":"user","content":{"type":"image","data":"AA==","mimeType":"image/png"}}]}' ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"unknown"}}\n' "$id"; continue ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"##;

/// The instructions of a connected server are kept trimmed, its resources listed and
/// read, its prompts listed and fetched, each joined as OpenCode joins them.
#[cfg(unix)]
#[test]
fn a_server_s_instructions_resources_and_prompts_are_reached() {
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("docs", FULL_STDIO)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher);
    // Not connected yet: nothing to say.
    assert!(hub.instructions().is_empty());
    let listed = hub.resources("docs", &|| false).unwrap();
    assert_eq!(listed["resources"][0]["uri"], "docs://guide");
    assert_eq!(
        listed["resourceTemplates"][0]["uriTemplate"],
        "docs://page/{id}"
    );
    assert_eq!(
        hub.instructions(),
        [("docs".to_owned(), "Read docs://guide first.".to_owned())]
    );
    let read = hub
        .read_resource("docs", "docs://guide", &|| false)
        .unwrap();
    assert_eq!(read["contents"][0]["text"], "# Guide");
    let prompts = hub.prompts(None, &|| false).unwrap();
    assert_eq!(prompts["docs"][0]["name"], "review code");
    assert_eq!(prompts["docs"][0]["arguments"][0]["required"], true);
    let long = hub
        .prompt("docs", "review code", json!({ "topic": "rust" }), &|| false)
        .unwrap();
    assert_eq!(prompt_text(&long), "long review\n# Guide");
    let short = json!({ "topic": "rust", "style": "short" });
    let short = hub.prompt("docs", "review code", short, &|| false).unwrap();
    assert_eq!(prompt_text(&short), "short review");
}

/// A server that announced neither resources nor prompts is never asked for them: it
/// would exit on such a request, and its tools stay reachable on the same process.
#[cfg(unix)]
#[test]
fn a_server_is_not_asked_for_what_it_did_not_announce() {
    let script = FAKE_STDIO.replace(
        "*'\"name\":\"crash\"'*)",
        "*'\"method\":\"resources/'*|*'\"method\":\"prompts/'*) exit 9 ;;\n    *'\"name\":\"crash\"'*)",
    );
    let (launcher, started) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("plain", &script)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher);
    let listed = hub.resources("plain", &|| false).unwrap();
    assert_eq!(listed, json!({ "resources": [], "resourceTemplates": [] }));
    assert_eq!(
        hub.prompts(None, &|| false).unwrap(),
        json!({ "plain": [] })
    );
    let refused = hub.read_resource("plain", "x://y", &|| false).unwrap_err();
    assert!(refused.contains("\"resources\" capability"), "{refused}");
    let refused = hub.prompt("plain", "p", json!({}), &|| false).unwrap_err();
    assert!(refused.contains("\"prompts\" capability"), "{refused}");
    assert!(hub.instructions().is_empty());
    let called = hub.call("plain", "echo", json!({}), &|| false).unwrap();
    assert_eq!(called["content"][0]["text"], "echoed");
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A server whose listings page without end, each page one item of 64 KiB: the tools'
/// and the resources' listings stop at their cumulative bound, long before their
/// deadline, and the connection stays.
#[cfg(unix)]
#[test]
fn a_listing_that_pages_without_end_stops_at_its_bound() {
    let script = r#"
big=$(head -c 65536 /dev/zero | tr '\0' a)
n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && continue
  n=$((n+1))
  case "$line" in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{}}}' ;;
    *) r="{\"tools\":[{\"name\":\"t$n\",\"description\":\"$big\",\"inputSchema\":{}}],\"resources\":[{\"uri\":\"x://$n\",\"name\":\"$big\"}],\"nextCursor\":\"c$n\"}" ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"#;
    let (launcher, started) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("pages", script)],
        each(Duration::from_secs(60)),
    )
    .with_launcher(launcher);
    let begun = Instant::now();
    let tools = hub.tools(Some("pages"), &|| false).unwrap_err();
    assert!(tools.contains("tools/list: list too long"), "{tools}");
    let resources = hub.resources("pages", &|| false).unwrap_err();
    assert!(
        resources.contains("resources/list: list too long"),
        "{resources}"
    );
    assert!(
        begun.elapsed() < Duration::from_secs(30),
        "{:?}",
        begun.elapsed()
    );
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A server whose pages hold only a new `nextCursor`, never the expected list: each
/// such page counts, so every catalog stops at its page bound, not at its deadline.
#[cfg(unix)]
#[test]
fn pages_without_their_list_count_toward_the_page_bound() {
    let script = r#"
n=0
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && continue
  n=$((n+1))
  case "$line" in
    *'"method":"initialize"'*) r='{"protocolVersion":"2025-03-26","capabilities":{"tools":{},"resources":{},"prompts":{}}}' ;;
    *) r="{\"nextCursor\":\"c$n\"}" ;;
  esac
  printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$r"
done
"#;
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("pages", script)],
        each(Duration::from_secs(60)),
    )
    .with_launcher(launcher);
    let begun = Instant::now();
    let tools = hub.tools(Some("pages"), &|| false).unwrap_err();
    assert!(tools.contains("tools/list: list too long"), "{tools}");
    let resources = hub.resources("pages", &|| false).unwrap_err();
    assert!(
        resources.contains("resources/list: list too long"),
        "{resources}"
    );
    let prompts = hub.prompts(Some("pages"), &|| false).unwrap_err();
    assert!(prompts.contains("prompts/list: list too long"), "{prompts}");
    assert!(
        begun.elapsed() < Duration::from_secs(45),
        "{:?}",
        begun.elapsed()
    );
}

/// Backoffs short enough for a test: the ladders' shapes, in milliseconds.
fn quick() -> Backoff {
    Backoff {
        reconnect: Duration::from_millis(20),
        reconnect_max: Duration::from_millis(80),
        cold_start: [20, 40, 60, 80, 100, 120]
            .map(Duration::from_millis)
            .to_vec(),
    }
}

/// The `mcp.status` events since the last look, as `status` names.
fn statuses(hub: &mut Hub) -> Vec<String> {
    hub.take_events()
        .iter()
        .map(|e| {
            assert_eq!(e.kind, "mcp.status");
            e.payload["status"].as_str().unwrap().to_owned()
        })
        .collect()
}

/// A server that crashes during a call: the call fails and is not repeated, a call
/// within the backoff fails at once, and the first call after it reconnects.
#[cfg(unix)]
#[test]
fn a_crashed_stdio_server_reconnects_on_a_call_after_its_backoff() {
    let (launcher, started) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", FAKE_STDIO)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher)
    .with_backoff(Backoff {
        reconnect: Duration::from_millis(300),
        reconnect_max: Duration::from_millis(600),
        ..quick()
    });
    hub.call("fake", "echo", json!({}), &|| false).unwrap();
    assert_eq!(statuses(&mut hub), ["connected"]);
    let crashed = hub.call("fake", "crash", json!({}), &|| false).unwrap_err();
    assert!(
        crashed.contains("exit status: 3")
            && crashed.contains("crashing on purpose")
            && crashed.contains("next try at the next call"),
        "{crashed}"
    );
    let events = hub.take_events();
    assert_eq!(events[0].payload["status"], "failed");
    assert_eq!(events[0].payload["retryInMs"], 300);
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
    let early = hub.call("fake", "echo", json!({}), &|| false).unwrap_err();
    assert!(early.contains("next try possible in"), "{early}");
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
    std::thread::sleep(Duration::from_millis(350));
    let called = hub.call("fake", "echo", json!({}), &|| false).unwrap();
    assert_eq!(called["content"][0]["text"], "echoed");
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(statuses(&mut hub), ["connected"]);
}

/// A server that stops answering a call: the call fails once its bound passed, and the
/// server restarts on the next one.
#[cfg(unix)]
#[test]
fn a_stdio_server_that_stops_answering_fails_the_call_and_restarts() {
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", FAKE_STDIO)],
        each(Duration::from_secs(1)),
    )
    .with_launcher(launcher);
    let error = hub.call("fake", "hang", json!({}), &|| false).unwrap_err();
    assert_eq!(
        error,
        "MCP server fake: the stdio server no longer answers: no answer in 1 s; next try at the next call, in 1 s at the earliest"
    );
}

/// A stdio server slow (1.5 s) in one phase only: a short bound for that phase fails
/// it, while short bounds for the two others leave it whole. Startup, catalog and
/// execution each wait their own bound.
#[cfg(unix)]
#[test]
fn each_phase_of_a_server_waits_its_own_bound() {
    let (short, long) = (Duration::from_millis(700), Duration::from_secs(60));
    let phases = [
        "*'\"method\":\"initialize\"'*",
        "*'\"method\":\"tools/list\"'*",
        "*'\"name\":\"echo\"'*",
    ];
    for (phase, arm) in phases.iter().enumerate() {
        let slow = FAKE_STDIO.replace(&format!("{arm}) r="), &format!("{arm}) sleep 1.5; r="));
        // `echo` has no arm of its own: it answers through the last one.
        let slow = match phase {
            2 => slow.replace(
                "*) r='{\"content\"",
                "*'\"name\":\"echo\"'*) sleep 1.5; r='{\"content\":[{\"type\":\"text\",\"text\":\"echoed\"}]}' ;;\n    *) r='{\"content\"",
            ),
            _ => slow,
        };
        let bounds = |slow_phase: Duration, others: Duration| {
            let mut bounds = [others; 3];
            bounds[phase] = slow_phase;
            Timeouts {
                startup: bounds[0],
                catalog: bounds[1],
                execution: bounds[2],
            }
        };
        let reach = |timeouts: Timeouts| {
            let (launcher, _) = plain_launcher();
            let mut hub =
                Hub::new(vec![stdio_spec("fake", &slow)], timeouts).with_launcher(launcher);
            let started = Instant::now();
            let reached = hub
                .tools(Some("fake"), &|| false)
                .and_then(|_| hub.call("fake", "echo", json!({}), &|| false));
            (reached, started.elapsed())
        };
        let (failed, took) = reach(bounds(short, long));
        assert!(failed.is_err(), "phase {phase}: {failed:?}");
        assert!(took < Duration::from_secs(30), "phase {phase}: {took:?}");
        let (reached, _) = reach(bounds(long, short));
        assert_eq!(
            reached.unwrap()["content"][0]["text"],
            "echoed",
            "phase {phase}"
        );
    }
}

/// A server's own bound (OpenCode's per-server `timeout`) replaces the hub's for that
/// server only: a 1 s execution bound fails its hung call while the hub's is 60 s.
#[cfg(unix)]
#[test]
fn a_server_s_own_bound_replaces_the_hub_s() {
    let (launcher, _) = plain_launcher();
    let mut own = stdio_spec("own", FAKE_STDIO);
    own.timeouts.execution = Some(Duration::from_secs(1));
    let mut hub = Hub::new(vec![own], each(Duration::from_secs(60))).with_launcher(launcher);
    let started = Instant::now();
    let error = hub.call("own", "hang", json!({}), &|| false).unwrap_err();
    assert!(error.contains("no answer in 1 s"), "{error}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

/// A server that was connected, dropped, then fails to come back waits 1 s doubled at
/// each failure up to 10 s (here 20, 40, then 80 ms at most), with no limit; a
/// successful reconnection starts the ladder over.
#[cfg(unix)]
#[test]
fn a_dropped_server_waits_on_the_doubling_ladder_without_limit() {
    let dir = std::env::temp_dir().join(format!(
        "orcharness-kernel-mcp-ladder-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let broken = dir.join("broken");
    // Starts once; while `broken` exists, every later start fails.
    let script = format!(
        "if [ -e '{0}' ]; then echo 'still broken' >&2; exit 1; fi\ntouch '{0}'\n{FAKE_STDIO}",
        broken.display()
    );
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", &script)],
        each(Duration::from_millis(300)),
    )
    .with_launcher(launcher)
    .with_backoff(quick());
    hub.call("fake", "echo", json!({}), &|| false).unwrap();
    hub.take_events();
    let dropped = hub.call("fake", "hang", json!({}), &|| false).unwrap_err();
    assert!(dropped.contains("no longer answers"), "{dropped}");
    let mut waits = Vec::new();
    for _ in 0..5 {
        let events = hub.take_events();
        let failed = events.last().unwrap();
        assert_eq!(failed.payload["status"], "failed");
        waits.push(failed.payload["retryInMs"].as_u64().unwrap());
        std::thread::sleep(Duration::from_millis(100));
        let error = hub.call("fake", "echo", json!({}), &|| false).unwrap_err();
        assert!(error.contains("still broken"), "{error}");
    }
    assert_eq!(waits, [20, 40, 80, 80, 80]);
    std::fs::remove_file(&broken).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    hub.call("fake", "echo", json!({}), &|| false).unwrap();
    assert_eq!(statuses(&mut hub).last().unwrap(), "connected");
    let _ = std::fs::remove_dir_all(&dir);
}

/// An error the server returned is its answer: the connection stays.
#[cfg(unix)]
#[test]
fn a_json_rpc_error_from_a_stdio_server_is_quoted_as_it_is() {
    let (launcher, started) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", FAKE_STDIO)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher);
    let error = hub
        .call("fake", "refuse", json!({}), &|| false)
        .unwrap_err();
    assert_eq!(error, "MCP server fake: tools/call: refused by the server");
    hub.call("fake", "echo", json!({}), &|| false).unwrap();
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// A stop that comes `after` from now, as a user's Stop comes from another thread.
fn stop_after(after: Duration) -> impl Fn() -> bool {
    let at = Instant::now() + after;
    move || Instant::now() >= at
}

/// How long a wait stopped at 300 ms may take in all: the stop is seen within 50 ms;
/// the rest is margin for a loaded machine running the whole workspace's tests.
const STOPPED_WITHIN: Duration = Duration::from_millis(700);

/// A server stopped aside after a Stop, one that ignores the end of its input, is
/// gone once [`finish_cleanups`] returns: what a daemon waits for before it exits.
#[cfg(unix)]
#[test]
fn finish_cleanups_waits_for_a_server_stopped_aside() {
    let dir = std::env::temp_dir().join(format!(
        "orcharness-kernel-mcp-cleanup-{}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let pid = dir.join("server.pid");
    let script = format!("echo $$ > '{}'\n{FAKE_STDIO}\nexec sleep 30", pid.display());
    let (launcher, _) = plain_launcher();
    let mut hub =
        Hub::new(vec![stdio_spec("aside", &script)], Timeouts::default()).with_launcher(launcher);
    hub.tools(None, &|| false).unwrap();
    let stop = stop_after(Duration::from_millis(100));
    assert!(hub.call("aside", "hang", json!({}), &stop).is_err());
    let server: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert_eq!(finish_cleanups(Duration::from_secs(10)), 0);
    // SAFETY: signal 0 only checks that the process exists.
    assert_ne!(
        unsafe { libc::kill(server, 0) },
        0,
        "server {server} still runs"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A stdio server that answers its handshake and its listing, then never reads its
/// input again.
#[cfg(unix)]
const DEAF_STDIO: &str = r#"
IFS= read -r line
printf '{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unknown method"}}\n'
IFS= read -r line
printf '{"jsonrpc":"2.0","id":2,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{}}}}\n'
IFS= read -r line
IFS= read -r line
printf '{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"t","inputSchema":{"type":"object"}}]}}\n'
exec sleep 30
"#;

/// When a stop was first asked, and when it first said stop.
#[cfg(unix)]
type Asked = Arc<Mutex<(Option<Instant>, Option<Instant>)>>;

/// A stop for a call whose handshake is done: it is first asked once the request is
/// handed to the writer, then says stop 100 ms later, when the write has long been
/// blocked on a full pipe. When it said so, for timing the reaction alone.
#[cfg(unix)]
fn stop_on_blocked_write() -> (impl Fn() -> bool, Asked) {
    let seen = Arc::new(Mutex::new((None, None)));
    let state = seen.clone();
    let stop = move || {
        let mut state = state.lock().unwrap();
        let first = *state.0.get_or_insert_with(Instant::now);
        let stopping = first.elapsed() >= Duration::from_millis(100);
        if stopping {
            state.1.get_or_insert_with(Instant::now);
        }
        stopping
    };
    (stop, seen)
}

/// Writing a large request to a server that never reads it is cut by a Stop, and by
/// the call's deadline, not left blocked. The arguments are built and the handshake
/// done before anything is timed.
#[cfg(unix)]
#[test]
fn a_server_that_never_reads_a_large_request_is_cut_by_stop_and_by_deadline() {
    // Far more than a pipe holds (64 KiB on Linux, less on macOS).
    let arguments = json!({ "text": "x".repeat(1024 * 1024) });
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(vec![stdio_spec("deaf", DEAF_STDIO)], Timeouts::default())
        .with_launcher(launcher.clone());
    hub.tools(None, &|| false).unwrap();
    let (stop, seen) = stop_on_blocked_write();
    let error = hub.call("deaf", "t", arguments.clone(), &stop).unwrap_err();
    let returned = Instant::now();
    assert_eq!(error, format!("MCP server deaf: {INTERRUPTED}"));
    let stopped = seen.lock().unwrap().1.expect("the stop was asked");
    let reaction = returned - stopped;
    assert!(reaction < Duration::from_millis(400), "{reaction:?}");

    let execution = Duration::from_millis(300);
    let timeouts = Timeouts {
        execution,
        ..Timeouts::default()
    };
    let mut hub = Hub::new(vec![stdio_spec("deaf", DEAF_STDIO)], timeouts).with_launcher(launcher);
    hub.tools(None, &|| false).unwrap();
    let first_wait = Mutex::new(None);
    let never = || {
        first_wait.lock().unwrap().get_or_insert_with(Instant::now);
        false
    };
    let error = hub.call("deaf", "t", arguments, &never).unwrap_err();
    let returned = Instant::now();
    assert!(error.contains("no answer in 0 s"), "{error}");
    let waited = returned - first_wait.lock().unwrap().expect("the write was waited on");
    assert!(
        waited < execution + Duration::from_millis(400),
        "{waited:?}"
    );
}

/// A server that floods notifications while it works on a call: neither the Stop
/// nor the deadline is put off by them.
#[cfg(unix)]
#[test]
fn a_notification_flood_defeats_neither_stop_nor_deadline() {
    let flood = FAKE_STDIO.replace(
        "*'\"name\":\"hang\"'*) continue ;;",
        "*'\"name\":\"hang\"'*) while :; do printf '{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\"params\":{}}\\n'; done ;;",
    );
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(vec![stdio_spec("flood", &flood)], Timeouts::default())
        .with_launcher(launcher.clone());
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let stop = stop_after(Duration::from_millis(300));
    let error = hub.call("flood", "hang", json!({}), &stop).unwrap_err();
    assert_eq!(error, format!("MCP server flood: {INTERRUPTED}"));
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());

    let timeouts = Timeouts {
        execution: Duration::from_millis(300),
        ..Timeouts::default()
    };
    let mut hub = Hub::new(vec![stdio_spec("flood", &flood)], timeouts).with_launcher(launcher);
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let error = hub.call("flood", "hang", json!({}), &|| false).unwrap_err();
    assert!(error.contains("no answer in 0 s"), "{error}");
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());
}

/// An SSE server that pings during a call, then accepts orcharness's answer to the
/// ping without ever answering it: the Stop still ends the call at once.
#[test]
fn a_stop_ends_a_call_whose_ping_answer_the_sse_server_holds() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let (mut events, mut held) = (None, Vec::new());
        for mut socket in accept(listener, None) {
            let (line, _, body) = read_request(&mut socket);
            if line.starts_with("GET /sse") {
                send(&mut socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
                chunk(&mut socket, "event: endpoint\ndata: /message\n\n");
                events = Some(socket);
                continue;
            }
            // The answer to the ping: accepted, never answered.
            if body.get("id") == Some(&json!("p1")) {
                held.push(socket);
                continue;
            }
            send(
                &mut socket,
                "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
            );
            let reply = match (body.get("method").and_then(Value::as_str), body.get("id")) {
                (Some("tools/call"), Some(_)) => {
                    json!({ "jsonrpc": "2.0", "id": "p1", "method": "ping" })
                }
                (Some(method), Some(id)) => result(id, method),
                _ => continue,
            };
            chunk(
                events.as_mut().unwrap(),
                &format!("event: message\ndata: {reply}\n\n"),
            );
        }
    });
    let spec = ServerSpec::parse(&format!("sse=sse:http://127.0.0.1:{port}/sse")).unwrap();
    let mut hub = Hub::new(vec![spec], Timeouts::default());
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let stop = stop_after(Duration::from_millis(300));
    let error = hub.call("sse", "t", json!({}), &stop).unwrap_err();
    assert_eq!(error, format!("MCP server sse: {INTERRUPTED}"));
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());
}

/// A streamable HTTP server that answers a call with an event stream that keeps
/// sending, and never the answer: the call's deadline still ends it.
#[test]
fn steady_output_does_not_extend_the_deadline_of_a_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for mut socket in accept(listener, None) {
            let (_, _, body) = read_request(&mut socket);
            let method = body["method"].as_str().unwrap_or("").to_string();
            match body.get("id") {
                Some(_) if method == "tools/call" => {
                    std::thread::spawn(move || {
                        send(&mut socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
                        loop {
                            chunk(&mut socket, "event: message\ndata: {}\n\n");
                            std::thread::sleep(Duration::from_millis(50));
                        }
                    });
                }
                None => send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                ),
                Some(id) => {
                    let reply = result(id, &method).to_string();
                    send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
                }
            }
        }
    });
    let timeouts = Timeouts {
        execution: Duration::from_millis(300),
        ..Timeouts::default()
    };
    let mut hub = Hub::new(vec![spec_http(port)], timeouts);
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let error = hub.call("db", "query", json!({}), &|| false).unwrap_err();
    assert!(error.contains("no answer in 0 s"), "{error}");
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());
}

/// A Stop while a stdio tool call hangs (its bound is 12 h): the call ends at once
/// with the interrupted error, never replayed; the next call reaches a new process,
/// which is no restart.
#[cfg(unix)]
#[test]
fn a_stop_ends_a_hung_stdio_call_at_once_and_the_next_call_reconnects() {
    let (launcher, started) = plain_launcher();
    let mut hub =
        Hub::new(vec![stdio_spec("fake", FAKE_STDIO)], Timeouts::default()).with_launcher(launcher);
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let error = hub
        .call(
            "fake",
            "hang",
            json!({}),
            &stop_after(Duration::from_millis(300)),
        )
        .unwrap_err();
    let took = begun.elapsed();
    assert_eq!(error, format!("MCP server fake: {INTERRUPTED}"));
    assert!(took < STOPPED_WITHIN, "{took:?}");
    let called = hub.call("fake", "echo", json!({}), &|| false).unwrap();
    assert_eq!(called["content"][0]["text"], "echoed");
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 2);
    // Connected twice, no failure in between: an interruption is none. Its connection
    // gone, the server is `pending` until the next call connects it.
    assert_eq!(
        statuses(&mut hub),
        ["connected", "pending", "connected"],
        "no failure journaled"
    );
}

/// A Stop while a stdio server is still in its handshake ends `mcp.tools` at once,
/// and its next start is no restart either.
#[cfg(unix)]
#[test]
fn a_stop_ends_a_listing_while_the_server_starts() {
    let (launcher, _) = plain_launcher();
    let slow = FAKE_STDIO.replace(
        "*'\"method\":\"initialize\"'*) r=",
        "*'\"method\":\"initialize\"'*) sleep 30; r=",
    );
    let mut hub =
        Hub::new(vec![stdio_spec("fake", &slow)], Timeouts::default()).with_launcher(launcher);
    let begun = Instant::now();
    let error = hub
        .tools(None, &stop_after(Duration::from_millis(300)))
        .unwrap_err();
    assert_eq!(error, format!("MCP server fake: {INTERRUPTED}"));
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());
    assert!(hub.take_events().is_empty());
}

/// The same Stop on a streamable HTTP call the server holds: the call ends at once,
/// and the server sees its connection closed, so no answer can come late.
#[test]
fn a_stop_ends_a_held_http_call_at_once_and_closes_its_socket() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (held_tx, held) = std::sync::mpsc::channel::<Conn>();
    std::thread::spawn(move || {
        for mut socket in accept(listener, None) {
            let (_, _, body) = read_request(&mut socket);
            let method = body["method"].as_str().unwrap_or("").to_string();
            match body.get("id") {
                _ if method == "tools/call" => held_tx.send(socket).unwrap(),
                None => send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                ),
                Some(id) => {
                    let reply = result(id, &method).to_string();
                    send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
                }
            }
        }
    });
    let mut hub = Hub::new(vec![spec_http(port)], Timeouts::default());
    hub.tools(None, &|| false).unwrap();
    let begun = Instant::now();
    let error = hub
        .call(
            "db",
            "query",
            json!({}),
            &stop_after(Duration::from_millis(300)),
        )
        .unwrap_err();
    assert_eq!(error, format!("MCP server db: {INTERRUPTED}"));
    assert!(begun.elapsed() < STOPPED_WITHIN, "{:?}", begun.elapsed());
    // The server reads the end of its connection: the client closed it.
    let mut socket = held.recv_timeout(Duration::from_secs(1)).unwrap();
    let (read_tx, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = read_tx.send(socket.read(&mut [0u8; 64]).map_err(|e| e.kind()));
    });
    let got = read
        .recv_timeout(Duration::from_secs(2))
        .expect("socket left open");
    assert!(matches!(got, Ok(0) | Err(_)), "{got:?}");
    hub.tools(None, &|| false).unwrap();
}

/// A remote server that never answers a call: the call fails once its execution
/// bound passed, while the handshake and the listing answered within theirs.
#[test]
fn a_silent_http_call_fails_at_its_execution_bound() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for mut socket in accept(listener, None) {
            let (_, _, body) = read_request(&mut socket);
            let method = body["method"].as_str().unwrap_or("").to_string();
            match body.get("id") {
                _ if method == "tools/call" => held.push(socket),
                None => send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                ),
                Some(id) => {
                    let reply = result(id, &method).to_string();
                    send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
                }
            }
        }
    });
    let timeouts = Timeouts {
        execution: Duration::from_millis(500),
        ..each(Duration::from_secs(60))
    };
    let mut hub = Hub::new(vec![spec_http(port)], timeouts);
    let started = Instant::now();
    let error = hub.call("db", "query", json!({}), &|| false).unwrap_err();
    assert!(error.starts_with("MCP server db: "), "{error}");
    assert!(started.elapsed() < Duration::from_secs(30));
}

/// A server that never answered waits 2, 8, 32, 128, 512 then 2048 s (here 20 to
/// 120 ms), then is given up for the task: no call starts it again, until
/// `harness_mcp_connect` clears it.
#[cfg(unix)]
#[test]
fn a_server_that_never_answered_waits_on_the_cold_ladder_then_is_given_up() {
    let (launcher, started) = plain_launcher();
    let dying = stdio_spec("dying", "echo 'cannot start' >&2; exit 1");
    let mut hub = Hub::new(vec![dying], each(Duration::from_secs(5)))
        .with_launcher(launcher)
        .with_backoff(quick());
    let mut waits = Vec::new();
    for _ in 0..7 {
        let error = hub.tools(Some("dying"), &|| false).unwrap_err();
        assert!(error.contains("cannot start"), "{error}");
        let events = hub.take_events();
        waits.push(events.last().and_then(|e| e.payload["retryInMs"].as_u64()));
        std::thread::sleep(Duration::from_millis(130));
    }
    assert_eq!(
        waits,
        [
            Some(20),
            Some(40),
            Some(60),
            Some(80),
            Some(100),
            Some(120),
            None
        ]
    );
    // Each attempt starts it twice: it dies on `auto`'s probe, and is started again for
    // `initialize` (OpenCode, `client.ts`).
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 14);
    let again = hub.call("dying", "t", json!({}), &|| false).unwrap_err();
    assert!(again.contains("no more tries"), "{again}");
    let listing = hub.tools(None, &|| false).unwrap();
    assert!(listing["dying"]["error"]
        .as_str()
        .unwrap()
        .contains("cannot start"));
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 14);
    hub.controls().connect("dying").unwrap();
    assert!(hub.tools(Some("dying"), &|| false).is_err());
    assert_eq!(started.load(std::sync::atomic::Ordering::SeqCst), 16);
}

/// A server that cannot start at all is gone (OpenCode's `missing`): never tried again,
/// and nothing runs without the harness's launcher.
#[test]
fn a_stdio_server_without_launcher_or_whose_launch_fails_never_runs() {
    let spec = ServerSpec {
        name: "fs".into(),
        transport: TransportKind::Stdio,
        url: None,
        command: Some(vec!["server".into()]),
        headers: Vec::new(),
        env: Vec::new(),
        secrets: Vec::new(),
        cwd: None,
        timeouts: PhaseTimeouts::default(),
        codemode: None,
        protocol: None,
        oauth: None,
        credential_scope: "cli".into(),
        package: None,
        imposed: false,
    };
    let mut bare = Hub::new(vec![spec.clone()], each(Duration::from_secs(5)));
    assert!(bare
        .tools(Some("fs"), &|| false)
        .unwrap_err()
        .contains("no launcher"));
    let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = tries.clone();
    let refused: Launcher = Arc::new(move |_: &ServerSpec| {
        counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err("command not found: server".into())
    });
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)))
        .with_launcher(refused)
        .with_backoff(quick());
    for _ in 0..3 {
        let error = hub.call("fs", "t", json!({}), &|| false).unwrap_err();
        assert!(
            error.contains("not found") && error.contains("no more tries"),
            "{error}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), 1);
    let events = hub.take_events();
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(events[0].payload.get("retryInMs").is_none());
}

/// Closing the task's hub stops the server and what it started.
#[cfg(unix)]
#[test]
fn dropping_the_hub_stops_the_server_and_its_children() {
    let dir = std::env::temp_dir().join(format!("orcharness-kernel-mcp-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let pid_file = dir.join("child.pid");
    let script = format!(
        "sleep 300 & echo $! > '{}'\n{FAKE_STDIO}",
        pid_file.display()
    );
    let (launcher, _) = plain_launcher();
    let mut hub = Hub::new(
        vec![stdio_spec("fake", &script)],
        each(Duration::from_secs(5)),
    )
    .with_launcher(launcher);
    hub.tools(None, &|| false).unwrap();
    let child: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // SAFETY: signal 0 only checks that the process exists.
    let alive = || unsafe { libc::kill(child, 0) } == 0;
    assert!(alive());
    drop(hub);
    let deadline = Instant::now() + Duration::from_secs(5);
    while alive() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(), "the server's child {child} outlived the hub");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Stopping a server goes as in OpenCode: its stdin closed first, and a server that
/// exits then gets no signal; one that does not gets SIGTERM after the grace, and
/// one that ignores SIGTERM gets SIGKILL after the second wait.
#[cfg(unix)]
#[test]
fn a_server_is_stopped_by_its_stdin_then_sigterm_then_sigkill() {
    use crate::stdio::{StdioServer, CLOSE_GRACE, FORCE_KILL_AFTER};
    let dir =
        std::env::temp_dir().join(format!("orcharness-kernel-mcp-stop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let stop = |name: &str, script: &str| {
        let said = dir.join(name);
        let script = script.replace("SAID", &said.display().to_string());
        let server = StdioServer::spawn(
            {
                let mut command = std::process::Command::new("/bin/sh");
                command.args(["-c", &script]);
                command
            },
            Changed::default(),
        )
        .unwrap();
        // Long enough for the shell to set its trap.
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        drop(server);
        let took = started.elapsed();
        (std::fs::read_to_string(&said).unwrap_or_default(), took)
    };
    let trap = "trap 'echo term > SAID; exit 0' TERM";
    let (said, took) = stop("eof", &format!("{trap}; cat > /dev/null; echo eof > SAID"));
    assert_eq!(said, "eof\n");
    assert!(took < CLOSE_GRACE, "{took:?}");

    let (said, took) = stop("term", &format!("{trap}; while :; do sleep 0.05; done"));
    assert_eq!(said, "term\n");
    assert!(
        took >= CLOSE_GRACE && took < CLOSE_GRACE + FORCE_KILL_AFTER,
        "{took:?}"
    );

    // A server that exits on its own and leaves a child working: the child gets the
    // same sequence, SIGTERM after the grace, then SIGKILL.
    let pid = dir.join("child.pid");
    let child = format!(
        "(trap 'echo term >> SAID' TERM; while :; do sleep 0.05; done) & echo $! > '{}'; exit 0",
        pid.display()
    );
    let (said, took) = stop("orphan", &child);
    assert_eq!(said, "term\n");
    assert!(took >= CLOSE_GRACE + FORCE_KILL_AFTER, "{took:?}");
    let child: i32 = std::fs::read_to_string(&pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    // SAFETY: signal 0 only checks that the process exists.
    while unsafe { libc::kill(child, 0) } == 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(
        Instant::now() < deadline,
        "the server's child {child} outlived it"
    );

    let (said, took) = stop("kill", "trap '' TERM; while :; do sleep 0.05; done");
    assert_eq!(said, "");
    assert!(took >= CLOSE_GRACE + FORCE_KILL_AFTER, "{took:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Declared headers go with every request, and an error that quotes one (a
/// server echoing what it got) reaches the caller with the secret masked.
#[test]
fn declared_headers_are_sent_and_never_quoted_back() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let got = seen.clone();
    std::thread::spawn(move || {
        for mut socket in accept(listener, None) {
            let (_, headers, body) = read_request(&mut socket);
            let auth = headers
                .iter()
                .find(|(n, _)| n == "authorization")
                .map(|(_, v)| v.clone())
                .unwrap_or_default();
            got.lock().unwrap().push(auth.clone());
            let method = body["method"].as_str().unwrap_or("").to_string();
            let Some(id) = body.get("id") else {
                send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                );
                continue;
            };
            if method == "tools/call" {
                let text = format!("refused for {auth}");
                send(
                    &mut socket,
                    &format!(
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: {}\r\n\r\n{text}",
                        text.len()
                    ),
                );
                continue;
            }
            let reply = result(id, &method).to_string();
            send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
        }
    });
    let token = "tok-0123456789-secret".to_string();
    let mut spec = spec_http(port)
        .with_headers(vec![("Authorization".into(), format!("Bearer {token}"))])
        .unwrap();
    spec.secrets = vec![token.clone()];
    assert_eq!(spec.journal()["headers"], json!(["Authorization"]));
    assert!(!format!("{spec:?}").contains(&token));
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)));
    let error = hub.call("db", "query", json!({}), &|| false).unwrap_err();
    assert!(error.contains("403") && error.contains("***"), "{error}");
    assert!(!error.contains(&token), "{error}");
    let seen = seen.lock().unwrap();
    assert!(
        seen.len() >= 2 && seen.iter().all(|a| *a == format!("Bearer {token}")),
        "{seen:?}"
    );
}

#[test]
fn headers_and_variables_are_checked_before_anything_runs() {
    let header =
        |name: &str, value: &str| spec_http(1).with_headers(vec![(name.into(), value.into())]);
    assert!(header("X-Api-Key", "abc").is_ok());
    for (name, value) in [
        ("Mcp-Session-Id", "x"),
        ("Content-Length", "1"),
        ("A B", "x"),
        ("X", "a\r\nInjected: 1"),
    ] {
        assert!(header(name, value).is_err(), "{name}");
    }
    assert!(spec_http(1)
        .with_env(vec![("A".into(), "b".into())])
        .is_err());
    if cfg!(unix) {
        let stdio = ServerSpec::stdio("fs", vec!["srv".into()]).unwrap();
        assert!(stdio
            .clone()
            .with_env(vec![("TOKEN".into(), "x".into())])
            .is_ok());
        assert!(stdio
            .clone()
            .with_env(vec![("1A".into(), "x".into())])
            .is_err());
        assert!(stdio.with_headers(vec![("X".into(), "y".into())]).is_err());
    }
}

/// The `Host` of a server declared by address behind a reverse proxy.
const VIRTUAL_HOST: &str = "opentrack.pulseview.app";

/// A declared `Host` is a host with an optional port, declared once: anything else
/// skips the server with its reason. The other reserved headers stay refused.
#[test]
fn a_declared_host_is_a_host_with_an_optional_port() {
    let header = |value: &str| spec_http(1).with_headers(vec![("Host".into(), value.into())]);
    for value in [
        VIRTUAL_HOST,
        "example.test:8080",
        "192.168.1.230",
        "[::1]:9",
    ] {
        assert!(header(value).is_ok(), "{value}");
    }
    for value in [
        "a b",
        "h/p",
        "h:",
        "h:99999",
        "h\r\nX: 1",
        "",
        "[::1",
        "u@h",
    ] {
        let reason = header(value).unwrap_err();
        assert!(
            reason.starts_with("db: the Host header expects a host"),
            "{value}: {reason}"
        );
    }
    let twice = spec_http(1).with_headers(vec![
        ("Host".into(), "a".into()),
        ("host".into(), "b".into()),
    ]);
    assert_eq!(twice.unwrap_err(), "db: only one Host header");
    let reserved = spec_http(1).with_headers(vec![("Content-Length".into(), "1".into())]);
    assert_eq!(
        reserved.unwrap_err(),
        "db: header refused \"Content-Length\""
    );
}

/// A declared `Host` replaces the derived one, once, on every streamable HTTP request
/// (the 2026-07-28 probe and the legacy exchange alike).
#[test]
fn a_declared_host_goes_once_with_every_streamable_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
    std::thread::spawn(move || {
        for mut socket in accept(listener, None) {
            let (_, headers, body) = read_request(&mut socket);
            let method = body["method"].as_str().unwrap_or("").to_string();
            let hosts: Vec<String> = headers
                .into_iter()
                .filter(|(n, _)| n == "host")
                .map(|(_, v)| v)
                .collect();
            seen.lock().unwrap().push((method.clone(), hosts));
            let Some(id) = body.get("id") else {
                send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                );
                continue;
            };
            let reply = result(id, &method).to_string();
            send(&mut socket, &format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reply}", reply.len()));
        }
    });
    let spec = spec_http(port)
        .with_headers(vec![("Host".into(), VIRTUAL_HOST.into())])
        .unwrap();
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)));
    hub.call("db", "query", json!({}), &|| false).unwrap();
    let log = log.lock().unwrap();
    let methods: Vec<&str> = log.iter().map(|(m, _)| m.as_str()).collect();
    for method in ["server/discover", "initialize", "tools/call"] {
        assert!(methods.contains(&method), "{methods:?}");
    }
    assert!(
        log.iter().all(|(_, hosts)| hosts == &[VIRTUAL_HOST]),
        "{log:?}"
    );
}

/// The request line and `Host` values of each request an SSE server got. Its endpoint
/// is on its own origin, or with `cross` on another one (another port).
fn sse_hosts(cross: bool) -> Vec<(String, Vec<String>)> {
    let stream = TcpListener::bind("127.0.0.1:0").unwrap();
    let other = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = stream.local_addr().unwrap().port();
    let endpoint = match cross {
        true => format!(
            "http://127.0.0.1:{}/message",
            other.local_addr().unwrap().port()
        ),
        false => "/message".to_string(),
    };
    let events: Arc<Mutex<Option<Conn>>> = Arc::default();
    let log = Arc::new(Mutex::new(Vec::new()));
    let serve = |listener: TcpListener| {
        let (events, log, endpoint) = (events.clone(), log.clone(), endpoint.clone());
        std::thread::spawn(move || {
            for mut socket in accept(listener, None) {
                let (line, headers, body) = read_request(&mut socket);
                let hosts: Vec<String> = headers
                    .into_iter()
                    .filter(|(n, _)| n == "host")
                    .map(|(_, v)| v)
                    .collect();
                log.lock().unwrap().push((line.clone(), hosts));
                let mut guard = events.lock().unwrap();
                if line.starts_with("GET /sse") {
                    send(&mut socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n");
                    let stream = guard.insert(socket);
                    chunk(stream, &format!("event: endpoint\ndata: {endpoint}\n\n"));
                    continue;
                }
                send(
                    &mut socket,
                    "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\n\r\n",
                );
                if let (Some(method), Some(id)) = (body["method"].as_str(), body.get("id")) {
                    let reply = result(id, method);
                    let stream = guard.as_mut().unwrap();
                    chunk(stream, &format!("event: message\ndata: {reply}\n\n"));
                }
            }
        });
    };
    serve(stream);
    serve(other);
    let spec = ServerSpec::parse(&format!("browser=sse:http://127.0.0.1:{port}/sse"))
        .unwrap()
        .with_headers(vec![("Host".into(), VIRTUAL_HOST.into())])
        .unwrap();
    let mut hub = Hub::new(vec![spec], each(Duration::from_secs(5)));
    let tools = hub.tools(None, &|| false).unwrap();
    assert_eq!(tools["browser"][0]["name"], "browser_navigate");
    let log = log.lock().unwrap().clone();
    log
}

/// On SSE, the declared `Host` goes once with the stream and each post to its origin.
#[test]
fn a_declared_host_goes_once_with_every_sse_request_to_its_origin() {
    let log = sse_hosts(false);
    assert!(log.iter().any(|(l, _)| l.starts_with("POST")), "{log:?}");
    assert!(
        log.iter().all(|(_, hosts)| hosts == &[VIRTUAL_HOST]),
        "{log:?}"
    );
}

/// An SSE endpoint on another origin gets the Host of its own URL, as it never gets
/// the access token: the declared one belongs to the server's origin.
#[test]
fn a_declared_host_never_goes_to_an_sse_endpoint_on_another_origin() {
    let log = sse_hosts(true);
    let (stream, posts): (Vec<_>, Vec<_>) = log.iter().partition(|(l, _)| l.starts_with("GET"));
    assert_eq!(stream.len(), 1, "{log:?}");
    assert_eq!(stream[0].1, [VIRTUAL_HOST]);
    assert!(!posts.is_empty(), "{log:?}");
    assert!(
        posts
            .iter()
            .all(|(_, hosts)| hosts.len() == 1 && hosts[0].starts_with("127.0.0.1:")),
        "{log:?}"
    );
}

/// A server cut for good ends whatever it is doing, now, and nothing starts it again; its
/// neighbour does not notice.
#[cfg(unix)]
#[test]
fn a_cut_server_ends_idle_working_or_connecting_and_never_comes_back() {
    let starts = Arc::new(Mutex::new(Vec::new()));
    let (plain, _) = plain_launcher();
    let seen = starts.clone();
    let launcher: Launcher = Arc::new(move |spec: &ServerSpec| {
        seen.lock().unwrap().push(spec.name.clone());
        plain(spec)
    });
    let count = |name: &str| {
        starts
            .lock()
            .unwrap()
            .iter()
            .filter(|one| *one == name)
            .count()
    };
    let mute = "while read -r line; do :; done";
    let specs = vec![
        stdio_spec("idle", FAKE_STDIO),
        stdio_spec("working", FAKE_STDIO),
        stdio_spec("connecting", mute),
        stdio_spec("other", FAKE_STDIO),
    ];
    let mut hub = Hub::new(specs, Timeouts::default()).with_launcher(launcher);
    let controls = hub.controls();
    for name in ["idle", "working", "other"] {
        hub.tools(Some(name), &|| false).unwrap();
    }
    assert!(!controls.gone("idle") && !controls.gone("working"));

    let ends = |name: &str| {
        let limit = Instant::now() + Duration::from_secs(10);
        while !controls.gone(name) {
            assert!(Instant::now() < limit, "{name}");
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    controls.cut("idle");
    ends("idle");
    // The two others wait on their server when they are cut, from another thread.
    for (name, busy) in [("working", "hang"), ("connecting", "anything")] {
        let cutter = std::thread::spawn({
            let controls = controls.clone();
            move || {
                std::thread::sleep(Duration::from_millis(300));
                assert!(!controls.gone(name), "{name}: at work");
                controls.cut(name);
                Instant::now()
            }
        });
        let error = hub.call(name, busy, json!({}), &|| false).unwrap_err();
        let ended = Instant::now();
        let cut = cutter.join().unwrap();
        assert_eq!(error, lifecycle::cut_error(name));
        let took = ended.saturating_duration_since(cut);
        assert!(took < Duration::from_millis(700), "{name}: {took:?}");
        ends(name);
    }
    // Neither a call, a listing nor a client's own switch starts one again.
    for name in ["idle", "working", "connecting"] {
        let before = count(name);
        assert!(controls.connect(name).is_err(), "{name}");
        assert!(hub.call(name, "t", json!({}), &|| false).is_err());
        assert!(hub.tools(Some(name), &|| false).is_err());
        assert_eq!(count(name), before, "{name}");
    }
    assert!(hub
        .call("other", "browser_navigate", json!({}), &|| false)
        .is_ok());
    assert_eq!(count("other"), 1);
}
