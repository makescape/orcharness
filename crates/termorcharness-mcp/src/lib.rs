//! MCP servers of a task, reached by the harness (host side), never by the
//! engine: the model calls them from the kernel with `termorcharness.mcp(...)`, and
//! each call goes through the policy and the journal like any host call.
//!
//! Transports: legacy SSE (`GET` event stream + `POST` to the announced
//! endpoint) and streamable HTTP (`POST`, JSON or event-stream answer, session
//! header), each over `http://` or `https://` ([`Tls`]); and stdio, a process
//! started by the harness's [`Launcher`] under the sandbox, restarted at most
//! [`MAX_RESTARTS`] times, then disabled ([`Hub::take_events`]). One
//! connection per server, opened on first use and kept for the task, so
//! server-side state (a browser page) survives across cells.
mod http;
pub mod redact;
mod spec;
mod stdio;
mod supervise;
mod tls;

use http::{next_event, request, Response, Url};
pub use rustls::pki_types::CertificateDer;
use serde_json::{json, Value};
pub use spec::{valid_name, ServerSpec, TransportKind};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};
pub use stdio::Launcher;
use stdio::StdioServer;
use supervise::Supervisor;
pub use supervise::{HubEvent, MAX_RESTARTS};
pub use tls::Tls;

/// Protocol version termorcharness asks for; servers answer with the one they speak.
pub const PROTOCOL_VERSION: &str = "2025-03-26";

/// Transport failure: the connection is dropped and reopened on next use.
/// Server errors (JSON-RPC `error`) keep the connection.
#[derive(Debug)]
enum Failure {
    Transport(String),
    Server(String),
    /// A stdio server that could not be started at all (no launcher, missing
    /// program, sandbox refused): not a crash, so not restarted.
    Launch(String),
    /// A stdio server still running that stopped answering (no reply in time, or
    /// its stream broke): handled as a transport failure, but the sandbox may be
    /// the cause ([`SANDBOX_HINT`]).
    Unresponsive(String),
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Transport(m)
            | Failure::Server(m)
            | Failure::Launch(m)
            | Failure::Unresponsive(m) => m,
        }
    }
}

/// Harness text for a sandboxed stdio server that stopped answering, never mixed
/// with the server's: after its error, or as the `hint` of its listing entry. Only
/// the user grants `unsandboxed`, in their own `mcp.json`, never a tool call.
pub const SANDBOX_HINT: &str = "Ce serveur tourne dans le bac à sable du harness (pas de réseau sauf accord, son propre HOME, le dossier personnel de l'utilisateur refusé) : c'est peut-être pour cela qu'il ne répond pas. Seul l'utilisateur peut le lancer hors bac à sable, en ajoutant \"termorcharness\": {\"unsandboxed\": true} à ce serveur dans son propre mcp.json (<data>/mcp.json) ; le modèle ne peut pas l'accorder.";

fn transport(error: impl std::fmt::Display) -> Failure {
    Failure::Transport(error.to_string())
}

trait Transport: Send {
    /// Sends one JSON-RPC message; with `id`, waits for its response.
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        timeout: Duration,
    ) -> Result<Option<Value>, Failure>;
}

fn json_post(
    url: &Url,
    message: &Value,
    extra: &[(&str, &str)],
    timeout: Duration,
    tls: &Tls,
) -> Result<Response, Failure> {
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
    ];
    headers.extend_from_slice(extra);
    let body = serde_json::to_vec(message).map_err(transport)?;
    let response = request(url, "POST", &headers, Some(&body), timeout, tls).map_err(transport)?;
    if !(200..300).contains(&response.status) {
        let status = response.status;
        let text = response.text(2000).unwrap_or_default();
        return Err(transport(format!("HTTP {status} : {}", text.trim())));
    }
    Ok(response)
}

/// The response to `id` among messages (a single object or a batch).
fn response_to(value: Value, id: u64) -> Option<Value> {
    match value {
        Value::Array(items) => items.into_iter().find_map(|item| response_to(item, id)),
        message if message.get("method").is_none() && message.get("id") == Some(&json!(id)) => {
            Some(message)
        }
        _ => None,
    }
}

/// Waits for the response to `id` among the messages of `inbox`, answering the
/// server's own requests (`ping`…) with `answer`: the server waits for them.
fn await_reply(
    inbox: &Receiver<Value>,
    id: u64,
    timeout: Duration,
    mut answer: impl FnMut(&Value) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    let deadline = Instant::now() + timeout;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let incoming = match inbox.recv_timeout(left) {
            Ok(value) => value,
            Err(RecvTimeoutError::Timeout) => {
                return Err(transport(format!(
                    "pas de réponse en {} s",
                    timeout.as_secs()
                )))
            }
            Err(RecvTimeoutError::Disconnected) => {
                return Err(transport("flux fermé par le serveur"))
            }
        };
        if let Some(response) = response_to(incoming.clone(), id) {
            return Ok(response);
        }
        if let (Some(method), Some(request_id)) = (incoming.get("method"), incoming.get("id")) {
            let reply = match method.as_str() {
                Some("ping") => json!({ "jsonrpc": "2.0", "id": request_id, "result": {} }),
                _ => json!({ "jsonrpc": "2.0", "id": request_id,
                             "error": { "code": -32601, "message": "not supported by termorcharness" } }),
            };
            answer(&reply)?;
        }
    }
}

/// Legacy SSE transport: a reader thread forwards the stream's messages.
struct Sse {
    endpoint: Url,
    inbox: Receiver<Value>,
    socket: std::net::TcpStream,
    tls: Tls,
    headers: Vec<(String, String)>,
}

/// The declared headers of a server, as `request` takes them.
fn header_refs(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

impl Sse {
    fn connect(
        url: &Url,
        timeout: Duration,
        tls: Tls,
        headers: Vec<(String, String)>,
    ) -> Result<Self, Failure> {
        let mut sent = vec![("Accept", "text/event-stream")];
        sent.extend(header_refs(&headers));
        let response = request(url, "GET", &sent, None, timeout, &tls).map_err(transport)?;
        if response.status != 200 || !response.is_event_stream() {
            let status = response.status;
            return Err(transport(format!(
                "GET {} : HTTP {status}, flux d'événements attendu",
                url.path
            )));
        }
        let socket = response.socket.try_clone().map_err(transport)?;
        // The stream may stay idle for long: only the endpoint wait is bounded.
        socket.set_read_timeout(None).map_err(transport)?;
        let (endpoint_tx, endpoint_rx) = mpsc::channel();
        let (tx, inbox) = mpsc::channel();
        let mut body = response.body;
        std::thread::spawn(move || {
            while let Ok(Some(event)) = next_event(&mut body) {
                match event.kind.as_str() {
                    "endpoint" => {
                        let _ = endpoint_tx.send(event.data);
                    }
                    "message" => {
                        if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                            if tx.send(value).is_err() {
                                break;
                            }
                        }
                    }
                    _ => {}
                }
            }
        });
        let endpoint = endpoint_rx
            .recv_timeout(timeout)
            .map_err(|_| transport("le serveur SSE n'a pas annoncé d'endpoint"))?;
        Ok(Self {
            endpoint: url.join(&endpoint).map_err(transport)?,
            inbox,
            socket,
            tls,
            headers,
        })
    }
}

impl Transport for Sse {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        timeout: Duration,
    ) -> Result<Option<Value>, Failure> {
        let headers = header_refs(&self.headers);
        let _ = json_post(&self.endpoint, message, &headers, timeout, &self.tls)?.text(64 * 1024);
        let Some(id) = id else { return Ok(None) };
        let (endpoint, tls) = (&self.endpoint, &self.tls);
        await_reply(&self.inbox, id, timeout, |reply| {
            json_post(endpoint, reply, &headers, timeout, tls)?
                .text(64 * 1024)
                .map(drop)
                .map_err(transport)
        })
        .map(Some)
    }
}

impl Drop for Sse {
    fn drop(&mut self) {
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
    }
}

/// Streamable HTTP transport: one POST per message, session kept by header.
struct Streamable {
    url: Url,
    session: Option<String>,
    tls: Tls,
    headers: Vec<(String, String)>,
}

impl Transport for Streamable {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        timeout: Duration,
    ) -> Result<Option<Value>, Failure> {
        let session = self.session.clone();
        let mut extra = header_refs(&self.headers);
        if let Some(session) = session.as_deref() {
            extra.push(("Mcp-Session-Id", session));
        }
        let mut response = json_post(&self.url, message, &extra, timeout, &self.tls)?;
        if let Some(session) = response.header("mcp-session-id") {
            self.session = Some(session.to_string());
        }
        let Some(id) = id else {
            let _ = response.text(64 * 1024);
            return Ok(None);
        };
        if response.is_event_stream() {
            while let Some(event) = next_event(&mut response.body).map_err(transport)? {
                if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                    if let Some(found) = response_to(value, id) {
                        return Ok(Some(found));
                    }
                }
            }
            return Err(transport("flux fermé sans réponse"));
        }
        let text = response.text(64 * 1024 * 1024).map_err(transport)?;
        let value: Value = serde_json::from_str(&text)
            .map_err(|e| transport(format!("réponse JSON invalide : {e}")))?;
        response_to(value, id)
            .map(Some)
            .ok_or_else(|| transport("réponse sans l'identifiant de la requête"))
    }
}

pub struct Client {
    transport: Box<dyn Transport>,
    next_id: u64,
    timeout: Duration,
    /// The tools this connection's last `tools/list` marked `readOnlyHint: true`;
    /// `None` before any listing. Only the server says it, never a call.
    read_only: Option<BTreeSet<String>>,
}

impl Client {
    /// The MCP handshake over a transport just opened.
    fn connect(transport: Box<dyn Transport>, timeout: Duration) -> Result<Self, Failure> {
        let mut client = Self {
            transport,
            next_id: 0,
            timeout,
            read_only: None,
        };
        client.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "termorcharness", "version": env!("CARGO_PKG_VERSION") },
            }),
        )?;
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        client.transport.send(&notification, None, timeout)?;
        Ok(client)
    }

    fn request(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = self
            .transport
            .send(&message, Some(id), self.timeout)?
            .ok_or_else(|| transport("aucune réponse"))?;
        if let Some(error) = reply.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| error.to_string(), str::to_string);
            return Err(Failure::Server(format!("{method} : {text}")));
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    fn list_tools(&mut self) -> Result<Vec<Value>, Failure> {
        let mut tools = Vec::new();
        let mut read_only = BTreeSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let page = self.request("tools/list", params)?;
            if let Some(items) = page.get("tools").and_then(Value::as_array) {
                read_only.extend(
                    items
                        .iter()
                        .filter(|tool| tool["annotations"]["readOnlyHint"] == Value::Bool(true))
                        .filter_map(|tool| tool["name"].as_str().map(str::to_owned)),
                );
                tools.extend(items.iter().map(|tool| {
                    json!({
                        "name": tool.get("name"),
                        "description": tool.get("description"),
                        "inputSchema": tool.get("inputSchema"),
                    })
                }));
            }
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) if !next.is_empty() && cursor.as_deref() != Some(next) => {
                    cursor = Some(next.into())
                }
                _ => {
                    self.read_only = Some(read_only);
                    return Ok(tools);
                }
            }
        }
    }
}

/// Why a server could not be reached: the error, and whether [`SANDBOX_HINT`]
/// goes with it.
struct Unreached {
    message: String,
    sandbox_hint: bool,
}

impl From<String> for Unreached {
    fn from(message: String) -> Self {
        Self {
            message,
            sandbox_hint: false,
        }
    }
}

impl Unreached {
    /// The error as one text, the hint after the server's own words.
    fn text(self) -> String {
        match self.sandbox_hint {
            true => format!("{}. {SANDBOX_HINT}", self.message),
            false => self.message,
        }
    }
}

/// The task's MCP servers and their open connections.
pub struct Hub {
    servers: Vec<ServerSpec>,
    /// Each server's secrets, sorted once ([`redact::Masks`]).
    masks: BTreeMap<String, redact::Masks>,
    clients: BTreeMap<String, Client>,
    timeout: Duration,
    tls: Tls,
    /// `None`: stdio servers are refused, nothing could sandbox them.
    launcher: Option<Launcher>,
    supervisor: Supervisor,
}

impl Hub {
    pub fn new(servers: Vec<ServerSpec>, timeout: Duration) -> Self {
        let masks = servers
            .iter()
            .map(|spec| (spec.name.clone(), redact::Masks::new(&spec.secrets)))
            .collect();
        Self {
            servers,
            masks,
            clients: BTreeMap::new(),
            timeout,
            tls: Tls::default(),
            launcher: None,
            supervisor: Supervisor::default(),
        }
    }

    /// The roots of `https://` servers; the system's by default.
    pub fn with_tls(mut self, tls: Tls) -> Self {
        self.tls = tls;
        self
    }

    /// How stdio servers start: the harness wraps them in their sandbox.
    pub fn with_launcher(mut self, launcher: Launcher) -> Self {
        self.launcher = Some(launcher);
        self
    }

    pub fn servers(&self) -> &[ServerSpec] {
        &self.servers
    }

    /// Restarts and disablings of stdio servers since the last call, for the journal.
    pub fn take_events(&mut self) -> Vec<HubEvent> {
        let mut events = self.supervisor.take_events();
        for event in &mut events {
            let server = event.payload["server"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if let Some(reason) = event.payload["reason"].as_str() {
                event.payload["reason"] = Value::String(self.mask(&server, reason));
            }
        }
        events
    }

    fn open(&self, spec: &ServerSpec) -> Result<Box<dyn Transport>, Failure> {
        let url = || Url::parse(spec.url.as_deref().unwrap_or_default()).map_err(transport);
        Ok(match spec.transport {
            TransportKind::Sse => Box::new(Sse::connect(
                &url()?,
                self.timeout,
                self.tls.clone(),
                spec.headers.clone(),
            )?),
            TransportKind::StreamableHttp => Box::new(Streamable {
                url: url()?,
                session: None,
                tls: self.tls.clone(),
                headers: spec.headers.clone(),
            }),
            TransportKind::Stdio => {
                let launcher = self.launcher.as_ref().ok_or_else(|| {
                    Failure::Launch(
                        "no launcher: a stdio server only starts in the harness sandbox".into(),
                    )
                })?;
                let command = launcher(spec).map_err(Failure::Launch)?;
                Box::new(StdioServer::spawn(command)?)
            }
        })
    }

    /// Opens a connection; a stdio server is started again after a failure of
    /// its handshake, within its restarts. A launch error is not retried.
    fn connect(&mut self, spec: &ServerSpec) -> Result<Client, String> {
        let name = spec.name.as_str();
        let error = |failure: Failure| format!("MCP server {name}: {}", failure.message());
        if spec.transport != TransportKind::Stdio {
            return self
                .open(spec)
                .and_then(|transport| Client::connect(transport, self.timeout))
                .map_err(error);
        }
        loop {
            self.supervisor.before_launch(name)?;
            let transport = self.open(spec).map_err(error)?;
            self.supervisor.launched(name);
            match Client::connect(transport, self.timeout) {
                Ok(client) => return Ok(client),
                Err(failure) => self.supervisor.failed(name, &failure.message())?,
            }
        }
    }

    /// [`Hub::reach`], its error with the server's secrets masked: a server may
    /// echo a header, a stdio one print its variables on stderr.
    fn with_client<T>(
        &mut self,
        name: &str,
        action: impl FnOnce(&mut Client) -> Result<T, Failure>,
    ) -> Result<T, Unreached> {
        self.reach(name, action).map_err(|mut error| {
            error.message = self.mask(name, &error.message);
            error
        })
    }

    fn mask(&self, name: &str, text: &str) -> String {
        match self.masks.get(name) {
            Some(masks) => masks.text(text).into_owned(),
            None => text.to_owned(),
        }
    }

    fn reach<T>(
        &mut self,
        name: &str,
        action: impl FnOnce(&mut Client) -> Result<T, Failure>,
    ) -> Result<T, Unreached> {
        let spec = self
            .servers
            .iter()
            .find(|s| s.name == name)
            .ok_or_else(|| {
                let known: Vec<_> = self.servers.iter().map(|s| s.name.as_str()).collect();
                format!(
                    "unknown MCP server {name:?} (configured: {})",
                    known.join(", ")
                )
            })?
            .clone();
        if !self.clients.contains_key(name) {
            let client = self.connect(&spec)?;
            self.clients.insert(name.into(), client);
        }
        let client = self.clients.get_mut(name).expect("connected above");
        match action(client) {
            Ok(value) => Ok(value),
            Err(Failure::Server(message)) => Err(format!("MCP server {name}: {message}").into()),
            Err(failure) => {
                // Dropping the client stops a stdio process; never retried here,
                // since a tool call may not be safe to repeat.
                self.clients.remove(name);
                let sandbox_hint = matches!(failure, Failure::Unresponsive(_)) && !spec.unsandboxed;
                let message = failure.message();
                if spec.transport == TransportKind::Stdio {
                    // The journaled reason (`mcp.restarted`, `mcp.disabled`) is the
                    // failure alone, without the hint.
                    let message = match self.supervisor.failed(name, &message) {
                        Ok(()) => {
                            format!("MCP server {name}: {message}; it restarts on the next call")
                        }
                        Err(disabled) => disabled,
                    };
                    return Err(Unreached {
                        message,
                        sandbox_hint,
                    });
                }
                Err(format!("MCP server {name}: {message}").into())
            }
        }
    }

    /// `{server: [{name, description, inputSchema}…]}`, or `{server: {"error": …}}`
    /// for a server that cannot be reached, with `"hint": SANDBOX_HINT` beside its
    /// error when the sandbox may be the cause. One server asked: its error as `Err`.
    pub fn tools(&mut self, server: Option<&str>) -> Result<Value, String> {
        let names: Vec<String> = match server {
            Some(name) => vec![name.to_string()],
            None => self.servers.iter().map(|s| s.name.clone()).collect(),
        };
        let mut listing = serde_json::Map::new();
        for name in names {
            let entry = match self.with_client(&name, Client::list_tools) {
                Ok(tools) => self.masked(&name, Value::Array(tools)),
                Err(error) if server.is_some() => return Err(error.text()),
                Err(error) if error.sandbox_hint => {
                    json!({ "error": error.message, "hint": SANDBOX_HINT })
                }
                Err(error) => json!({ "error": error.message }),
            };
            listing.insert(name, entry);
        }
        Ok(Value::Object(listing))
    }

    /// Whether `server` listed `tool` with `annotations.readOnlyHint: true` on its
    /// current connection, listing its tools first if this connection has not. A server
    /// out of reach, or a tool it did not mark, is not read-only.
    pub fn read_only(&mut self, server: &str, tool: &str) -> bool {
        let listed = |client: &mut Client| match &client.read_only {
            Some(names) => Ok(names.contains(tool)),
            None => client
                .list_tools()
                .map(|_| client.read_only.as_ref().is_some_and(|n| n.contains(tool))),
        };
        self.with_client(server, listed).unwrap_or(false)
    }

    /// The MCP `tools/call` result as the server sent it (`content`, `isError`…), the
    /// server's secrets masked in it: a result with `isError` may echo a header.
    pub fn call(&mut self, server: &str, tool: &str, arguments: Value) -> Result<Value, String> {
        let params = json!({ "name": tool, "arguments": arguments });
        self.with_client(server, |client| client.request("tools/call", params))
            .map(|result| self.masked(server, result))
            .map_err(Unreached::text)
    }

    fn masked(&self, name: &str, mut value: Value) -> Value {
        if let Some(masks) = self.masks.get(name) {
            masks.value(&mut value);
        }
        value
    }
}

/// What the journal keeps of a `tools/call` result: text cut, binary content
/// reduced to its type and size.
pub fn journal_summary(result: &Value) -> Value {
    const TEXT: usize = 2000;
    let content: Vec<Value> = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                        let cut = (0..=TEXT.min(text.len()))
                            .rev()
                            .find(|i| text.is_char_boundary(*i))
                            .unwrap_or(0);
                        json!({ "type": "text", "text": &text[..cut], "bytes": text.len() })
                    }
                    kind => json!({
                        "type": kind, "mimeType": item.get("mimeType"),
                        "bytes": item.get("data").and_then(Value::as_str).map_or(0, str::len),
                    }),
                })
                .collect()
        })
        .unwrap_or_default();
    json!({ "isError": result.get("isError"), "content": content })
}

#[cfg(test)]
mod tests;
