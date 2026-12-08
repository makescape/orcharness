//! MCP servers of a task, reached by the harness (host side), never by the
//! engine: the model calls them from the kernel with `termorcharness.mcp(...)`, and
//! each call goes through the policy and the journal like any host call.
//!
//! Transports: legacy SSE (`GET` event stream + `POST` to the announced
//! endpoint) and streamable HTTP (`POST`, JSON or event-stream answer, session
//! header), each over `http://` or `https://` ([`Tls`]); and stdio, a plain process
//! started by the harness's [`Launcher`], restarted at most [`MAX_RESTARTS`] times,
//! then disabled ([`Hub::take_events`]). One connection per server, opened on first
//! use and kept for the task, so server-side state (a browser page) survives across
//! cells. Each phase has its own bound ([`Timeouts`]), as in OpenCode.
mod http;
pub mod redact;
mod spec;
mod stdio;
mod supervise;
mod tls;

use http::{next_event, request, Hangup, Response, Url};
pub use rustls::pki_types::CertificateDer;
use serde_json::{json, Value};
pub use spec::{
    oauth_view, valid_name, OAuth, OAuthClient, PhaseTimeouts, Protocol, ServerSpec, TransportKind,
};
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

/// Longest wait to open a connection and finish the MCP handshake (`initialize`).
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for each page of a server's tools (`tools/list`).
pub const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for one tool call (`tools/call`); a server's progress does not extend it.
pub const EXECUTION_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);

/// The bound of each phase of a server's life, for every transport: OpenCode's
/// defaults (`packages/core/src/mcp/client.ts`). Each one bounds connecting, writing
/// and every read of its phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub startup: Duration,
    pub catalog: Duration,
    pub execution: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            startup: STARTUP_TIMEOUT,
            catalog: CATALOG_TIMEOUT,
            execution: EXECUTION_TIMEOUT,
        }
    }
}

/// Asked by the caller while it waits on a server (a user's Stop, the task or the
/// daemon closing): true ends the wait with [`INTERRUPTED`], as OpenCode aborts a tool
/// call with its session.
pub type Stop<'a> = &'a dyn Fn() -> bool;

/// Why a call ended when its caller stopped it: neither a timeout nor a failure of
/// the server. The call is never replayed, and does not count as a restart.
pub const INTERRUPTED: &str =
    "appel interrompu par l'arrêt demandé (ni délai dépassé, ni panne du serveur), non rejoué";

/// How often a wait looks at its [`Stop`] and its deadline, whatever arrives.
const STOP_POLL: Duration = Duration::from_millis(50);

/// Longest wait for termorcharness's own answer to a server's request (an SSE
/// `ping`), within the phase it comes in.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Transport failure: the connection is dropped and reopened on next use.
/// Server errors (JSON-RPC `error`) keep the connection.
#[derive(Debug)]
enum Failure {
    Transport(String),
    Server(String),
    /// A stdio server that could not be started at all (no launcher, missing
    /// program): not a crash, so not restarted.
    Launch(String),
    /// The caller stopped the wait ([`Stop`]): the request may still run on the
    /// server, so the connection is dropped, never read again.
    Interrupted,
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Transport(m) | Failure::Server(m) | Failure::Launch(m) => m,
            Failure::Interrupted => INTERRUPTED.to_owned(),
        }
    }
}

fn transport(error: impl std::fmt::Display) -> Failure {
    Failure::Transport(error.to_string())
}

/// One phase's wait (startup, catalog, a call): an absolute deadline and the caller's
/// stop, looked at on every pass of every wait of the phase (connecting, writing,
/// reading), whatever arrived. Progress from the server never moves the deadline.
#[derive(Clone, Copy)]
struct Wait<'a> {
    deadline: Instant,
    /// The phase's whole bound, for the message once it passed.
    timeout: Duration,
    stop: Stop<'a>,
}

impl<'a> Wait<'a> {
    fn new(timeout: Duration, stop: Stop<'a>) -> Self {
        Self {
            deadline: Instant::now() + timeout,
            timeout,
            stop,
        }
    }

    /// A wait of its own inside this one: `limit` at most, never past this deadline.
    fn within(self, limit: Duration) -> Self {
        let inner = Self::new(limit, self.stop);
        match inner.deadline < self.deadline {
            true => inner,
            false => self,
        }
    }

    /// What is left of the phase, or why it is over.
    fn left(&self) -> Result<Duration, Failure> {
        if (self.stop)() {
            return Err(Failure::Interrupted);
        }
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(transport(format!(
                "pas de réponse en {} s",
                self.timeout.as_secs()
            )));
        }
        Ok(left)
    }

    /// The next value of `receiver`; `None` once its sender is gone.
    fn next<T>(&self, receiver: &Receiver<T>) -> Result<Option<T>, Failure> {
        loop {
            let left = self.left()?;
            match receiver.recv_timeout(left.min(STOP_POLL)) {
                Ok(value) => return Ok(Some(value)),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Ok(None),
            }
        }
    }
}

trait Transport: Send {
    /// Sends one JSON-RPC message; with `id`, waits for its response, within `wait`.
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
    ) -> Result<Option<Value>, Failure>;
}

/// Runs one HTTP exchange on a thread of its own, the caller looking at `wait`: once
/// stopped or past the deadline, its socket is closed, so the thread ends and its
/// answer, if any, is never read. `work` gets what is left of the phase, which bounds
/// each of its reads and writes too.
fn off_thread<T: Send + 'static>(
    wait: Wait,
    work: impl FnOnce(&Hangup, Duration) -> Result<T, Failure> + Send + 'static,
) -> Result<T, Failure> {
    let left = wait.left()?;
    let hangup = Hangup::default();
    let (done, result) = mpsc::channel();
    let socket = hangup.clone();
    std::thread::spawn(move || {
        let _ = done.send(work(&socket, left));
    });
    match wait.next(&result) {
        Ok(Some(result)) => result,
        Ok(None) => Err(transport("échange HTTP perdu")),
        Err(over) => {
            hangup.close();
            Err(over)
        }
    }
}

fn json_post(
    url: &Url,
    message: &Value,
    extra: &[(&str, &str)],
    timeout: Duration,
    tls: &Tls,
    hangup: &Hangup,
) -> Result<Response, Failure> {
    let mut headers = vec![
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
    ];
    headers.extend_from_slice(extra);
    let body = serde_json::to_vec(message).map_err(transport)?;
    let response =
        request(url, "POST", &headers, Some(&body), timeout, tls, hangup).map_err(transport)?;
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
/// server's own requests (`ping`…) with `answer`: the server waits for them. Stop and
/// deadline are looked at before each message, so a flood of notifications defeats
/// neither.
fn await_reply(
    inbox: &Receiver<Value>,
    id: u64,
    wait: Wait,
    mut answer: impl FnMut(&Value, Wait) -> Result<(), Failure>,
) -> Result<Value, Failure> {
    loop {
        let incoming = wait
            .next(inbox)?
            .ok_or_else(|| transport("flux fermé par le serveur"))?;
        if let Some(response) = response_to(incoming.clone(), id) {
            return Ok(response);
        }
        if let (Some(method), Some(request_id)) = (incoming.get("method"), incoming.get("id")) {
            let reply = match method.as_str() {
                Some("ping") => json!({ "jsonrpc": "2.0", "id": request_id, "result": {} }),
                _ => json!({ "jsonrpc": "2.0", "id": request_id,
                             "error": { "code": -32601, "message": "not supported by termorcharness" } }),
            };
            answer(&reply, wait)?;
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
    /// Opens the event stream and waits for its endpoint, within the startup `wait`.
    fn connect(
        url: &Url,
        tls: Tls,
        headers: Vec<(String, String)>,
        wait: Wait,
    ) -> Result<Self, Failure> {
        let (get, get_tls, get_headers) = (url.clone(), tls.clone(), headers.clone());
        let response = off_thread(wait, move |hangup, left| {
            let mut sent = vec![("Accept", "text/event-stream")];
            sent.extend(header_refs(&get_headers));
            request(&get, "GET", &sent, None, left, &get_tls, hangup).map_err(transport)
        })?;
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
        let endpoint = match wait.next(&endpoint_rx) {
            Ok(Some(endpoint)) => endpoint,
            failed => {
                let _ = socket.shutdown(std::net::Shutdown::Both);
                return Err(match failed {
                    Err(Failure::Interrupted) => Failure::Interrupted,
                    _ => transport("le serveur SSE n'a pas annoncé d'endpoint"),
                });
            }
        };
        Ok(Self {
            endpoint: url.join(&endpoint).map_err(transport)?,
            inbox,
            socket,
            tls,
            headers,
        })
    }

    /// Posts one message to the endpoint, within `wait`.
    fn post(&self, message: &Value, wait: Wait) -> Result<(), Failure> {
        let (endpoint, tls, headers) = (
            self.endpoint.clone(),
            self.tls.clone(),
            self.headers.clone(),
        );
        let posted = message.clone();
        off_thread(wait, move |hangup, left| {
            let headers = header_refs(&headers);
            let response = json_post(&endpoint, &posted, &headers, left, &tls, hangup)?;
            let _ = response.text(64 * 1024);
            Ok(())
        })
    }
}

impl Transport for Sse {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
    ) -> Result<Option<Value>, Failure> {
        self.post(message, wait)?;
        let Some(id) = id else { return Ok(None) };
        let inbox = std::mem::replace(&mut self.inbox, mpsc::channel().1);
        // Our answer to a `ping` goes through the same path, with its own short bound.
        let reply = await_reply(&inbox, id, wait, |reply, wait| {
            self.post(reply, wait.within(REPLY_TIMEOUT))
        });
        self.inbox = inbox;
        reply.map(Some)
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
        wait: Wait,
    ) -> Result<Option<Value>, Failure> {
        let (url, tls, headers) = (self.url.clone(), self.tls.clone(), self.headers.clone());
        let (session, posted) = (self.session.clone(), message.clone());
        let (session, reply) = off_thread(wait, move |hangup, left| {
            let mut extra = header_refs(&headers);
            if let Some(session) = session.as_deref() {
                extra.push(("Mcp-Session-Id", session));
            }
            let response = json_post(&url, &posted, &extra, left, &tls, hangup)?;
            let session = response.header("mcp-session-id").map(str::to_string);
            Ok((session, answer(response, id)))
        })?;
        if session.is_some() {
            self.session = session;
        }
        reply
    }
}

/// The answer to `id` in a streamable HTTP response, JSON or event stream.
fn answer(mut response: Response, id: Option<u64>) -> Result<Option<Value>, Failure> {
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

pub struct Client {
    transport: Box<dyn Transport>,
    next_id: u64,
    /// The tools this connection's last `tools/list` marked `readOnlyHint: true`;
    /// `None` before any listing. Only the server says it, never a call.
    read_only: Option<BTreeSet<String>>,
}

impl Client {
    fn new(transport: Box<dyn Transport>) -> Self {
        Self {
            transport,
            next_id: 0,
            read_only: None,
        }
    }

    /// The MCP handshake over a transport just opened, within the startup `wait`.
    fn handshake(&mut self, wait: Wait) -> Result<(), Failure> {
        self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "termorcharness", "version": env!("CARGO_PKG_VERSION") },
            }),
            wait,
        )?;
        let notification = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        self.transport.send(&notification, None, wait)?;
        Ok(())
    }

    fn request(&mut self, method: &str, params: Value, wait: Wait) -> Result<Value, Failure> {
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let reply = self
            .transport
            .send(&message, Some(id), wait)?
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

    /// Every page of `tools/list`, all within the catalog `wait`.
    fn list_tools(&mut self, wait: Wait) -> Result<Vec<Value>, Failure> {
        let mut tools = Vec::new();
        let mut read_only = BTreeSet::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let page = self.request("tools/list", params, wait)?;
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

/// The task's MCP servers and their open connections.
pub struct Hub {
    servers: Vec<ServerSpec>,
    /// Each server's secrets, sorted once ([`redact::Masks`]).
    masks: BTreeMap<String, redact::Masks>,
    clients: BTreeMap<String, Client>,
    timeouts: Timeouts,
    tls: Tls,
    /// `None`: stdio servers are refused, nothing could start them.
    launcher: Option<Launcher>,
    supervisor: Supervisor,
}

impl Hub {
    pub fn new(servers: Vec<ServerSpec>, timeouts: Timeouts) -> Self {
        let masks = servers
            .iter()
            .map(|spec| (spec.name.clone(), redact::Masks::new(&spec.secrets)))
            .collect();
        Self {
            servers,
            masks,
            clients: BTreeMap::new(),
            timeouts,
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

    /// How stdio servers start: the harness builds their command.
    pub fn with_launcher(mut self, launcher: Launcher) -> Self {
        self.launcher = Some(launcher);
        self
    }

    pub fn servers(&self) -> &[ServerSpec] {
        &self.servers
    }

    /// The bounds of `name`: its own phases over the hub's.
    fn bounds(&self, name: &str) -> Timeouts {
        self.servers
            .iter()
            .find(|spec| spec.name == name)
            .map_or(self.timeouts, |spec| spec.timeouts.over(self.timeouts))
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
            // A server's stderr: journaled on one line, nothing hidden.
            redact::printable_value(&mut event.payload);
        }
        events
    }

    fn open(&self, spec: &ServerSpec, wait: Wait) -> Result<Box<dyn Transport>, Failure> {
        let url = || Url::parse(spec.url.as_deref().unwrap_or_default()).map_err(transport);
        Ok(match spec.transport {
            TransportKind::Sse => Box::new(Sse::connect(
                &url()?,
                self.tls.clone(),
                spec.headers.clone(),
                wait,
            )?),
            TransportKind::StreamableHttp => Box::new(Streamable {
                url: url()?,
                session: None,
                tls: self.tls.clone(),
                headers: spec.headers.clone(),
            }),
            TransportKind::Stdio => {
                let launcher = self.launcher.as_ref().ok_or_else(|| {
                    Failure::Launch("no launcher: this harness starts no stdio server".into())
                })?;
                let command = launcher(spec).map_err(Failure::Launch)?;
                Box::new(StdioServer::spawn(command)?)
            }
        })
    }

    /// Opens a connection, opening and handshake within one startup deadline; a stdio
    /// server is started again after a failure of its handshake, within its restarts.
    /// A launch error is not retried, nor a start the caller stopped.
    fn connect(&mut self, spec: &ServerSpec, stop: Stop) -> Result<Client, String> {
        let name = spec.name.as_str();
        let error = |failure: Failure| format!("MCP server {name}: {}", failure.message());
        let startup = spec.timeouts.over(self.timeouts).startup;
        if spec.transport != TransportKind::Stdio {
            let wait = Wait::new(startup, stop);
            let mut client = Client::new(self.open(spec, wait).map_err(error)?);
            return match client.handshake(wait) {
                Ok(()) => Ok(client),
                Err(failure) => Err(error(failure)),
            };
        }
        loop {
            self.supervisor.before_launch(name)?;
            let wait = Wait::new(startup, stop);
            let mut client = Client::new(self.open(spec, wait).map_err(error)?);
            self.supervisor.launched(name);
            match client.handshake(wait) {
                Ok(()) => return Ok(client),
                Err(Failure::Interrupted) => return Err(self.interrupted(name, client)),
                Err(failure) => {
                    // Stopped aside before anything else, as for a call, so that what
                    // its group leaves behind never holds this thread.
                    stop_aside(client);
                    self.supervisor.failed(name, &failure.message())?
                }
            }
        }
    }

    /// The caller stopped a wait on `client`: the request may still run on the
    /// server, so the connection is never read again. It is stopped aside
    /// ([`stop_aside`]), so the caller is not held. The next call opens a new
    /// connection, which is no restart.
    fn interrupted(&mut self, name: &str, client: Client) -> String {
        self.supervisor.interrupted(name);
        stop_aside(client);
        format!("MCP server {name}: {INTERRUPTED}")
    }

    /// [`Hub::reach`], its error with the server's secrets masked: a server may
    /// echo a header, a stdio one print its variables on stderr.
    fn with_client<T>(
        &mut self,
        name: &str,
        stop: Stop,
        action: impl FnOnce(&mut Client) -> Result<T, Failure>,
    ) -> Result<T, String> {
        self.reach(name, stop, action)
            .map_err(|error| self.mask(name, &error))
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
        stop: Stop,
        action: impl FnOnce(&mut Client) -> Result<T, Failure>,
    ) -> Result<T, String> {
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
            let client = self.connect(&spec, stop)?;
            self.clients.insert(name.into(), client);
        }
        let client = self.clients.get_mut(name).expect("connected above");
        match action(client) {
            Ok(value) => Ok(value),
            Err(Failure::Server(message)) => Err(format!("MCP server {name}: {message}")),
            Err(Failure::Interrupted) => {
                let client = self.clients.remove(name).expect("used above");
                Err(self.interrupted(name, client))
            }
            Err(failure) => {
                // Dropping the client stops a stdio process, aside so that the error
                // comes at its deadline; never retried here, since a tool call may not
                // be safe to repeat.
                if let Some(client) = self.clients.remove(name) {
                    stop_aside(client);
                }
                let message = failure.message();
                if spec.transport == TransportKind::Stdio {
                    return Err(match self.supervisor.failed(name, &message) {
                        Ok(()) => {
                            format!("MCP server {name}: {message}; it restarts on the next call")
                        }
                        Err(disabled) => disabled,
                    });
                }
                Err(format!("MCP server {name}: {message}"))
            }
        }
    }

    /// `{server: [{name, description, inputSchema}…]}`, or `{server: {"error": …}}`
    /// for a server that cannot be reached. One server asked: its error as `Err`.
    /// Stopped (`stop`), the whole listing ends with [`INTERRUPTED`].
    pub fn tools(&mut self, server: Option<&str>, stop: Stop) -> Result<Value, String> {
        let names: Vec<String> = match server {
            Some(name) => vec![name.to_string()],
            None => self.servers.iter().map(|s| s.name.clone()).collect(),
        };
        let mut listing = serde_json::Map::new();
        for name in names {
            let catalog = self.bounds(&name).catalog;
            let listed = |client: &mut Client| client.list_tools(Wait::new(catalog, stop));
            let entry = match self.with_client(&name, stop, listed) {
                Ok(tools) => self.masked(&name, Value::Array(tools)),
                Err(error) if server.is_some() || stop() => return Err(error),
                Err(error) => json!({ "error": error }),
            };
            listing.insert(name, entry);
        }
        Ok(Value::Object(listing))
    }

    /// Whether `server` listed `tool` with `annotations.readOnlyHint: true` on its
    /// current connection, listing its tools first if this connection has not. A server
    /// out of reach, or a tool it did not mark, is not read-only. Stopped (`stop`) while
    /// it asks, the [`INTERRUPTED`] error: the caller ends there, never as if the tool
    /// were not read-only.
    pub fn read_only(&mut self, server: &str, tool: &str, stop: Stop) -> Result<bool, String> {
        let catalog = self.bounds(server).catalog;
        let listed = |client: &mut Client| match &client.read_only {
            Some(names) => Ok(names.contains(tool)),
            None => client
                .list_tools(Wait::new(catalog, stop))
                .map(|_| client.read_only.as_ref().is_some_and(|n| n.contains(tool))),
        };
        match self.with_client(server, stop, listed) {
            Ok(read_only) => Ok(read_only),
            Err(error) if stop() => Err(error),
            Err(_) => Ok(false),
        }
    }

    /// The MCP `tools/call` result as the server sent it (`content`, `isError`…), the
    /// server's secrets masked in it: a result with `isError` may echo a header.
    /// The whole call, writing included, has one execution deadline. Stopped
    /// (`stop`), it ends with [`INTERRUPTED`] and is never replayed.
    pub fn call(
        &mut self,
        server: &str,
        tool: &str,
        arguments: Value,
        stop: Stop,
    ) -> Result<Value, String> {
        let params = json!({ "name": tool, "arguments": arguments });
        let execution = self.bounds(server).execution;
        self.with_client(server, stop, |client| {
            client.request("tools/call", params, Wait::new(execution, stop))
        })
        .map(|result| self.masked(server, result))
    }

    fn masked(&self, name: &str, mut value: Value) -> Value {
        if let Some(masks) = self.masks.get(name) {
            masks.value(&mut value);
        }
        value
    }
}

/// Connections dropped aside after a stop ([`stop_aside`]), each a thread that ends
/// once its server is stopped.
static CLEANUPS: std::sync::Mutex<Vec<std::thread::JoinHandle<()>>> =
    std::sync::Mutex::new(Vec::new());

/// Drops `client` on a thread of its own (a stdio process stopped with its whole
/// sequence, up to 4 s), kept in [`CLEANUPS`] so that the daemon finishes it before it
/// exits ([`finish_cleanups`]).
fn stop_aside(client: Client) {
    let mut pending = CLEANUPS.lock().unwrap_or_else(|e| e.into_inner());
    pending.retain(|cleanup| !cleanup.is_finished());
    pending.push(std::thread::spawn(move || drop(client)));
}

/// Waits, `limit` at most, for the connections stopped aside to be gone: for a
/// process about to exit, which would otherwise leave a stdio server that ignores
/// the end of its input, and what it started, running. How many are left.
pub fn finish_cleanups(limit: Duration) -> usize {
    let deadline = Instant::now() + limit;
    loop {
        let mut pending = CLEANUPS.lock().unwrap_or_else(|e| e.into_inner());
        pending.retain(|cleanup| !cleanup.is_finished());
        if pending.is_empty() || Instant::now() >= deadline {
            return pending.len();
        }
        drop(pending);
        std::thread::sleep(STOP_POLL);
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
