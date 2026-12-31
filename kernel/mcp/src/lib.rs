//! MCP servers of a task, reached by the harness (host side), never by the
//! engine: the model calls them from the kernel with `tools.<server>.<tool>(...)`, and
//! each call goes through the policy and the journal like any host call.
//!
//! Transports: legacy SSE (`GET` event stream + `POST` to the announced
//! endpoint) and streamable HTTP (`POST`, JSON or event-stream answer, session
//! header), each over `http://` or `https://` ([`Tls`]); and stdio, a plain process
//! started by the harness's [`Launcher`]. One connection per server, opened on first
//! use and kept for the task, so server-side state (a browser page) survives across
//! cells. Each phase has its own bound ([`Timeouts`]), as in OpenCode.
//!
//! As OpenCode does (step 4, 08/12/2026): the protocol revision is negotiated per server
//! ([`protocol`], `protocol` of its configuration), a remote server may ask for an OAuth
//! login ([`oauth`]), each server has a [`Status`] and a failed one is reconnected by the
//! next call after its backoff ([`lifecycle`]), a `notifications/tools/list_changed`
//! makes the next catalog list the tools again, and each `tools/call` names the task in
//! its `_meta` ([`SESSION_META_KEY`]).
#![deny(missing_docs)]

mod held;
mod http;
mod lifecycle;
mod oauth;
mod protocol;
pub mod redact;
mod spec;
mod stdio;
mod tls;

pub use held::ClientServers;
use http::{next_event, request, Hangup, Response, Url};
pub use lifecycle::{Backoff, Busy, Controls, HubEvent, Status, WeakControls};
use lifecycle::{Clients, Outcome};
pub use oauth::{
    check_redirect, credential_reference, logout, signed_in, CredentialStore, Login, LoginOptions,
    LoginState, Registration, LOGIN_TIMEOUT, REFRESH_AHEAD,
};
use oauth::{Auth, AuthState};
use protocol::{envelope, modern_headers, Era, HeaderParam};
pub use protocol::{LEGACY_VERSION, LEGACY_VERSIONS, MODERN_VERSION, PROBE_TIMEOUT};
pub use rustls::pki_types::CertificateDer;
use serde_json::{json, Value};
pub use spec::{
    oauth_view, valid_name, OAuth, OAuthClient, Package, PhaseTimeouts, Protocol, ServerSpec,
    TransportKind,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use stdio::StdioServer;
pub use stdio::{Launch, Launcher};
pub use tls::Tls;

/// Whether each start of a stdio server waits for the user's word ([`Hub::with_hold`]).
pub type Hold = Arc<dyn Fn(&ServerSpec) -> bool + Send + Sync>;

/// The key of `tools/call`'s `_meta` that names the task calling (its id), as OpenCode
/// sends `ai.opencode/sessionID`: a remote server receives it.
pub const SESSION_META_KEY: &str = "orcharness/taskId";

/// Longest wait to open a connection and finish the MCP handshake (`initialize`).
pub const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for each page of a server's tools (`tools/list`).
pub const CATALOG_TIMEOUT: Duration = Duration::from_secs(30);
/// Longest wait for one tool call (`tools/call`); a server's progress does not extend it.
pub const EXECUTION_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);

/// How long the catalog waits after the last `notifications/tools/list_changed` before
/// it lists again (OpenCode's debounce, `tool/mcp.ts`).
pub const LIST_CHANGED_DEBOUNCE: Duration = Duration::from_millis(100);

/// Waits between the attempts to open a remote connection on a transient failure, while
/// the startup deadline holds (OpenCode's `retrying`: 250 ms, then 1 s).
const CONNECT_RETRIES: [Duration; 2] = [Duration::from_millis(250), Duration::from_secs(1)];

/// The bound of each phase of a server's life, for every transport: OpenCode's
/// defaults (`packages/core/src/mcp/client.ts`). Each one bounds connecting, writing
/// and every read of its phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Time allowed to connect and finish the initial protocol handshake.
    pub startup: Duration,
    /// Time allowed to fetch one page of the tool catalog.
    pub catalog: Duration,
    /// Time allowed to execute one tool call, including its response stream.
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
/// the server. The call is never replayed, and is no failure of the server.
pub const INTERRUPTED: &str =
    "call interrupted by the requested stop (neither a timeout nor a server failure), not replayed";

/// How often a wait looks at its [`Stop`] and its deadline, whatever arrives.
const STOP_POLL: Duration = Duration::from_millis(50);

/// Longest wait for orcharness's own answer to a server's request (an SSE
/// `ping`), within the phase it comes in.
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a request failed. A transport failure drops the connection, reopened by a later
/// call; a JSON-RPC error from the server keeps it.
#[derive(Debug)]
enum Failure {
    /// The connection broke, or could not be made.
    Transport(String),
    /// A wait passed its deadline.
    Timeout(String),
    /// The server answered with an HTTP error; `challenge` is its `WWW-Authenticate`.
    Http {
        status: u16,
        message: String,
        challenge: Option<String>,
    },
    /// The server's JSON-RPC error.
    Rpc { method: String, message: String },
    /// The server speaks no revision this connection may use.
    Protocol(String),
    /// A stdio server that could not be started at all (no launcher, missing
    /// program or folder): gone, not restarted.
    Launch(String),
    /// The server wants a login no stored credential answers.
    NeedsAuth(String),
    /// The caller stopped the wait ([`Stop`]): the request may still run on the
    /// server, so the connection is dropped, never read again.
    Interrupted,
}

impl Failure {
    fn message(self) -> String {
        match self {
            Failure::Transport(m)
            | Failure::Timeout(m)
            | Failure::Protocol(m)
            | Failure::Launch(m)
            | Failure::NeedsAuth(m) => m,
            Failure::Http { message, .. } => message,
            Failure::Rpc {
                method, message, ..
            } => format!("{method}: {message}"),
            Failure::Interrupted => INTERRUPTED.to_owned(),
        }
    }

    /// May work a moment later (OpenCode's `isTransient`): a dropped connection, or an
    /// overloaded or restarting server.
    fn transient(&self) -> bool {
        match self {
            Failure::Transport(_) => true,
            Failure::Http { status, .. } => {
                *status == 408 || *status == 429 || (*status >= 500 && *status != 501)
            }
            _ => false,
        }
    }

    /// What a failed first connection means for the next ones.
    fn outcome(&self) -> Outcome {
        match self {
            Failure::NeedsAuth(_) => Outcome::NeedsAuth,
            Failure::Launch(_) => Outcome::Gone,
            Failure::Http { status, .. } if *status == 404 || *status == 410 => Outcome::Gone,
            failure if failure.transient() => Outcome::Failed,
            Failure::Http { .. } | Failure::Rpc { .. } | Failure::Protocol(_) => Outcome::Refused,
            _ => Outcome::Failed,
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
            return Err(Failure::Timeout(format!(
                "no answer in {} s",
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

    /// Sleeps `pause` within this wait: a stop or the deadline ends it first.
    fn pause(&self, pause: Duration) -> Result<(), Failure> {
        let until = Instant::now() + pause;
        loop {
            let left = self.left()?;
            let rest = until.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                return Ok(());
            }
            std::thread::sleep(rest.min(left).min(STOP_POLL));
        }
    }
}

/// The most a listing (`tools/list`, `resources/list`, `prompts/list`…) keeps of all its
/// pages: a listing reaches the kernel in one frame (8 MiB), so it stops short of it.
const LISTING_BYTES: usize = 6 * 1024 * 1024;
/// The most pages a listing reads, empty ones included.
const LISTING_PAGES: usize = 1000;

/// What a listing took so far, refused once past [`LISTING_BYTES`] or [`LISTING_PAGES`]:
/// a server that pages without end, or with huge items, ends there, not at its deadline.
struct Listing<'a> {
    method: &'a str,
    bytes: usize,
    pages: usize,
}

impl<'a> Listing<'a> {
    fn new(method: &'a str) -> Self {
        Self {
            method,
            bytes: 0,
            pages: 0,
        }
    }

    /// Counts one page's `items`.
    fn take(&mut self, items: &[Value]) -> Result<(), Failure> {
        self.pages += 1;
        self.bytes += items
            .iter()
            .map(|item| serde_json::to_vec(item).map_or(0, |bytes| bytes.len()))
            .sum::<usize>();
        if self.bytes > LISTING_BYTES || self.pages > LISTING_PAGES {
            return Err(Failure::Rpc {
                method: self.method.to_owned(),
                message: format!(
                    "list too long: more than {} MiB or {LISTING_PAGES} pages",
                    LISTING_BYTES / (1024 * 1024)
                ),
            });
        }
        Ok(())
    }
}

/// When a server last said its tools changed (`notifications/tools/list_changed`),
/// set by whoever reads its messages.
type Changed = Arc<Mutex<Option<Instant>>>;

/// Notes `message` if it says the tools changed.
fn note_change(changed: &Changed, message: &Value) {
    let says = |m: &Value| {
        m.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed")
    };
    let any = match message {
        Value::Array(items) => items.iter().any(says),
        one => says(one),
    };
    if any {
        *changed.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    }
}

trait Transport: Send {
    /// Sends one JSON-RPC message with `headers` (HTTP only); with `id`, waits for its
    /// response, within `wait`.
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
        headers: &[(String, String)],
    ) -> Result<Option<Value>, Failure>;

    /// Whether what answers now is another server than the one this connection was opened with.
    fn replaced(&self) -> bool {
        false
    }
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
        // The exchange has the same time on its socket: once it is over, its read timeout
        // (`EAGAIN` on macOS) can come in before this thread sees the deadline, when it
        // wakes late on a loaded machine. The deadline is the cause then, as for a server
        // that never answers: a transport failure would retry a silent `auto` probe.
        Ok(Some(Err(failure))) => Err(wait.left().err().unwrap_or(failure)),
        Ok(Some(result)) => result,
        Ok(None) => Err(transport("HTTP exchange lost")),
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
        return Err(http_error(response));
    }
    Ok(response)
}

/// An HTTP error answer: its status, the start of its body, and its challenge.
fn http_error(response: Response) -> Failure {
    let status = response.status;
    let challenge = response.header("www-authenticate").map(str::to_owned);
    let text = response.text(2000).unwrap_or_default();
    Failure::Http {
        status,
        message: format!("HTTP {status}: {}", text.trim()),
        challenge,
    }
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
            .ok_or_else(|| transport("stream closed by the server"))?;
        if let Some(response) = response_to(incoming.clone(), id) {
            return Ok(response);
        }
        if let (Some(method), Some(request_id)) = (incoming.get("method"), incoming.get("id")) {
            let reply = match method.as_str() {
                Some("ping") => json!({ "jsonrpc": "2.0", "id": request_id, "result": {} }),
                _ => json!({ "jsonrpc": "2.0", "id": request_id,
                             "error": { "code": -32601, "message": "not supported by orcharness" } }),
            };
            answer(&reply, wait)?;
        }
    }
}

/// The declared headers of a server with `extra` over them (a name in `extra` replaces
/// a declared one), as `request` takes them.
fn merged<'a>(
    declared: &'a [(String, String)],
    extra: &'a [(String, String)],
) -> Vec<(&'a str, &'a str)> {
    declared
        .iter()
        .filter(|(name, _)| !extra.iter().any(|(e, _)| e.eq_ignore_ascii_case(name)))
        .chain(extra)
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect()
}

/// Legacy SSE transport: a reader thread forwards the stream's messages.
struct Sse {
    /// The URL of the stream: the access token goes to its origin only.
    base: Url,
    endpoint: Url,
    inbox: Receiver<Value>,
    socket: std::net::TcpStream,
    tls: Tls,
    headers: Vec<(String, String)>,
}

impl Sse {
    /// Opens the event stream and waits for its endpoint, within the startup `wait`.
    fn connect(
        url: &Url,
        tls: Tls,
        headers: Vec<(String, String)>,
        extra: &[(String, String)],
        wait: Wait,
        changed: Changed,
    ) -> Result<Self, Failure> {
        let (get, get_tls) = (url.clone(), tls.clone());
        let mut sent: Vec<(String, String)> = vec![("Accept".into(), "text/event-stream".into())];
        sent.extend(
            merged(&headers, extra)
                .into_iter()
                .map(|(n, v)| (n.to_owned(), v.to_owned())),
        );
        let response = off_thread(wait, move |hangup, left| {
            let sent: Vec<(&str, &str)> =
                sent.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
            request(&get, "GET", &sent, None, left, &get_tls, hangup).map_err(transport)
        })?;
        if response.status != 200 {
            return Err(http_error(response));
        }
        if !response.is_event_stream() {
            return Err(transport(format!(
                "GET {}: event stream expected",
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
                            note_change(&changed, &value);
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
                    _ => transport("the SSE server announced no endpoint"),
                });
            }
        };
        Ok(Self {
            base: url.clone(),
            endpoint: url.join(&endpoint).map_err(transport)?,
            inbox,
            socket,
            tls,
            headers,
        })
    }

    /// Posts one message to the endpoint, within `wait`. The access token and a
    /// declared `Host` go only to the stream's own origin.
    fn post(&self, message: &Value, wait: Wait, extra: &[(String, String)]) -> Result<(), Failure> {
        let same_origin = (
            self.endpoint.secure,
            &self.endpoint.host,
            self.endpoint.port,
        ) == (self.base.secure, &self.base.host, self.base.port);
        let extra: Vec<(String, String)> = extra
            .iter()
            .filter(|(name, _)| same_origin || !name.eq_ignore_ascii_case("authorization"))
            .cloned()
            .collect();
        let headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|(name, _)| same_origin || !name.eq_ignore_ascii_case("host"))
            .cloned()
            .collect();
        let (endpoint, tls) = (self.endpoint.clone(), self.tls.clone());
        let posted = message.clone();
        off_thread(wait, move |hangup, left| {
            let headers = merged(&headers, &extra);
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
        headers: &[(String, String)],
    ) -> Result<Option<Value>, Failure> {
        self.post(message, wait, headers)?;
        let Some(id) = id else { return Ok(None) };
        let inbox = std::mem::replace(&mut self.inbox, mpsc::channel().1);
        // Our answer to a `ping` goes through the same path, with its own short bound.
        let reply = await_reply(&inbox, id, wait, |reply, wait| {
            self.post(reply, wait.within(REPLY_TIMEOUT), headers)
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
    changed: Changed,
}

impl Transport for Streamable {
    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
        headers: &[(String, String)],
    ) -> Result<Option<Value>, Failure> {
        let (url, tls, declared) = (self.url.clone(), self.tls.clone(), self.headers.clone());
        // The session is the one `initialize` answered: it goes with every request after
        // it, never with the handshake itself (the SDK's `isHandshake`).
        let handshake = message.get("method").and_then(Value::as_str) == Some("initialize");
        let mut extra = headers.to_vec();
        if let (false, Some(session)) = (handshake, &self.session) {
            extra.push(("Mcp-Session-Id".into(), session.clone()));
        }
        let (posted, changed) = (message.clone(), self.changed.clone());
        let (session, reply) = off_thread(wait, move |hangup, left| {
            let sent = merged(&declared, &extra);
            let response = json_post(&url, &posted, &sent, left, &tls, hangup)?;
            let session = response.header("mcp-session-id").map(str::to_string);
            Ok((session, answer(response, id, &changed)))
        })?;
        if handshake {
            self.session = session;
        }
        reply
    }
}

/// The answer to `id` in a streamable HTTP response, JSON or event stream; a
/// notification on the way is noted ([`note_change`]).
fn answer(
    mut response: Response,
    id: Option<u64>,
    changed: &Changed,
) -> Result<Option<Value>, Failure> {
    let Some(id) = id else {
        let _ = response.text(64 * 1024);
        return Ok(None);
    };
    if response.is_event_stream() {
        while let Some(event) = next_event(&mut response.body).map_err(transport)? {
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                note_change(changed, &value);
                if let Some(found) = response_to(value, id) {
                    return Ok(Some(found));
                }
            }
        }
        return Err(transport("stream closed without an answer"));
    }
    let text = response.text(64 * 1024 * 1024).map_err(transport)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| transport(format!("invalid JSON answer: {e}")))?;
    note_change(changed, &value);
    response_to(value, id)
        .map(Some)
        .ok_or_else(|| transport("answer without the request id"))
}

/// An initialized MCP connection, including its negotiated protocol, tool catalog and optional OAuth state.
pub struct Client {
    transport: Box<dyn Transport>,
    next_id: u64,
    /// The negotiated revision; `Legacy("")` until the handshake answered.
    era: Era,
    /// The bearer token of an OAuth server; `None` for stdio and `oauth: false`.
    auth: Option<Auth>,
    changed: Changed,
    /// The tools of the last `tools/list`, kept until the server says they changed.
    tools: Option<Vec<Value>>,
    /// The tools this connection's last `tools/list` marked `readOnlyHint: true`;
    /// `None` before any listing. Only the server says it, never a call.
    read_only: Option<BTreeSet<String>>,
    /// The arguments each tool mirrors in `Mcp-Param-*` headers (2026-07-28).
    params: BTreeMap<String, Vec<HeaderParam>>,
    /// What the server announced (`capabilities` of `initialize` or `server/discover`):
    /// it is asked for prompts or resources only when it named them.
    capabilities: Value,
    /// Its `instructions`, trimmed, as it sent them; `None` when empty or absent.
    instructions: Option<String>,
    /// Set when its package is removed: every request on it ends.
    cut: Arc<AtomicBool>,
    /// Last, so dropped once the transport is: a server that is stopping is there until it ended.
    _there: Busy,
}

impl Client {
    fn new(
        transport: Box<dyn Transport>,
        auth: Option<Auth>,
        changed: Changed,
        cut: Arc<AtomicBool>,
        there: Busy,
    ) -> Self {
        Self {
            cut,
            _there: there,
            transport,
            next_id: 0,
            era: Era::Legacy(String::new()),
            auth,
            changed,
            tools: None,
            read_only: None,
            params: BTreeMap::new(),
            capabilities: Value::Null,
            instructions: None,
        }
    }

    /// Keeps what the server says of itself when a connection opens.
    fn announced(&mut self, result: &Value) {
        self.capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
        self.instructions = result
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
    }

    /// Whether the server announced `capability` (OpenCode's `advertised`): a request it
    /// did not announce is never sent.
    fn offers(&self, capability: &str) -> bool {
        !matches!(
            self.capabilities.get(capability),
            None | Some(Value::Null | Value::Bool(false))
        )
    }

    /// Refuses a request for a `capability` the server did not announce.
    fn require(&self, capability: &str, method: &str) -> Result<(), Failure> {
        match self.offers(capability) {
            true => Ok(()),
            false => Err(Failure::Rpc {
                method: method.to_owned(),
                message: format!("the server does not announce the \"{capability}\" capability"),
            }),
        }
    }

    /// Every page of a listing (`prompts/list`, `resources/list`…), the items under
    /// `key`, all within `wait` and [`Listing`]'s bounds.
    fn list_all(&mut self, method: &str, key: &str, wait: Wait) -> Result<Vec<Value>, Failure> {
        let mut items = Vec::new();
        let mut listing = Listing::new(method);
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let page = self.request(method, params, wait, Vec::new())?;
            // Every page counts, one without the expected list too.
            let found = page.get(key).and_then(Value::as_array);
            listing.take(found.map_or(&[][..], Vec::as_slice))?;
            if let Some(found) = found {
                items.extend(found.iter().cloned());
            }
            match page.get("nextCursor").and_then(Value::as_str) {
                Some(next) if !next.is_empty() && cursor.as_deref() != Some(next) => {
                    cursor = Some(next.into())
                }
                _ => return Ok(items),
            }
        }
    }

    /// The legacy handshake: `initialize`, the server's `protocolVersion` checked, then
    /// `notifications/initialized`.
    fn initialize(&mut self, wait: Wait) -> Result<(), Failure> {
        self.era = Era::Legacy(String::new());
        let result = self.request(
            "initialize",
            json!({
                "protocolVersion": LEGACY_VERSION,
                "capabilities": {},
                "clientInfo": protocol::client_info(),
            }),
            wait,
            Vec::new(),
        )?;
        let version = result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !LEGACY_VERSIONS.contains(&version) {
            return Err(Failure::Protocol(format!(
                "the server answers with protocol version {:?}, which orcharness does not speak ({})",
                redact::printable(&version.chars().take(40).collect::<String>()),
                LEGACY_VERSIONS.join(", ")
            )));
        }
        self.era = Era::Legacy(version.to_owned());
        self.announced(&result);
        self.notify("notifications/initialized", wait)
    }

    /// `server/discover` with the 2026-07-28 envelope: whether the server speaks it.
    fn discover(&mut self, wait: Wait) -> Result<bool, Failure> {
        let mut params = json!({});
        envelope(&mut params, MODERN_VERSION);
        let headers = modern_headers("server/discover", &params);
        let result = self.exchange("server/discover", params, wait, headers)?;
        let modern = protocol::speaks_modern(&result);
        if modern {
            self.announced(&result);
        }
        Ok(modern)
    }

    fn notify(&mut self, method: &str, wait: Wait) -> Result<(), Failure> {
        let cut = self.cut.clone();
        let stop = || cut.load(Ordering::SeqCst) || (wait.stop)();
        let wait = Wait {
            stop: &stop,
            ..wait
        };
        let mut headers = self.era.headers(method, &Value::Null);
        if let Some(token) = self.bearer(wait)? {
            headers.push(token);
        }
        let message = json!({ "jsonrpc": "2.0", "method": method });
        self.transport.send(&message, None, wait, &headers)?;
        Ok(())
    }

    fn bearer(&mut self, wait: Wait) -> Result<Option<(String, String)>, Failure> {
        Ok(match &mut self.auth {
            Some(auth) => auth
                .token(wait)?
                .map(|token| ("Authorization".to_owned(), format!("Bearer {token}"))),
            None => None,
        })
    }

    /// One request in the connection's revision (its envelope and headers), `extra`
    /// headers added.
    fn request(
        &mut self,
        method: &str,
        mut params: Value,
        wait: Wait,
        extra: Vec<(String, String)>,
    ) -> Result<Value, Failure> {
        let mut headers = self.era.headers(method, &params);
        headers.extend(extra);
        self.era.envelop(&mut params);
        let result = self.exchange(method, params, wait, headers)?;
        if self.era == Era::Modern {
            match result.get("resultType").and_then(Value::as_str) {
                None | Some("complete") => {}
                Some(kind) => {
                    return Err(Failure::Rpc {
                        method: method.to_owned(),
                        message: format!(
                            "the server answers {:?} (an input or a follow-up), which orcharness does not handle",
                            redact::printable(&kind.chars().take(40).collect::<String>())
                        ),
                    })
                }
            }
        }
        Ok(result)
    }

    /// Sends a request and reads its result; a 401 refreshes the token once and sends
    /// again (the server ran nothing), else is `needs_auth`.
    fn exchange(
        &mut self,
        method: &str,
        params: Value,
        wait: Wait,
        headers: Vec<(String, String)>,
    ) -> Result<Value, Failure> {
        let cut = self.cut.clone();
        let stop = || cut.load(Ordering::SeqCst) || (wait.stop)();
        let wait = Wait {
            stop: &stop,
            ..wait
        };
        self.next_id += 1;
        let id = self.next_id;
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let mut refreshed = false;
        let reply = loop {
            let mut sent = headers.clone();
            if let Some(token) = self.bearer(wait)? {
                sent.push(token);
            }
            match self.transport.send(&message, Some(id), wait, &sent) {
                Err(Failure::Http {
                    status: 401,
                    challenge,
                    ..
                }) => match &mut self.auth {
                    Some(auth) if !refreshed => {
                        auth.unauthorized(challenge.as_deref(), wait)?;
                        refreshed = true;
                    }
                    Some(_) => {
                        return Err(Failure::NeedsAuth(
                            "the server refuses the OAuth token even refreshed (HTTP 401): sign in again from the application (harness_mcp_login)".into(),
                        ))
                    }
                    None => {
                        return Err(Failure::NeedsAuth(
                            "the server asks for authorization (HTTP 401) and no OAuth sign-in is possible here (oauth: false, or no credentials vault)".into(),
                        ))
                    }
                },
                other => break other?.ok_or_else(|| transport("no answer"))?,
            }
        };
        if let Some(error) = reply.get("error") {
            let text = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| error.to_string(), str::to_string);
            return Err(Failure::Rpc {
                method: method.to_owned(),
                message: text,
            });
        }
        Ok(reply.get("result").cloned().unwrap_or(Value::Null))
    }

    /// The tools, listed again only when the server said they changed, once it has been
    /// quiet for [`LIST_CHANGED_DEBOUNCE`], or never listed on this connection.
    fn tools(&mut self, wait: Wait) -> Result<Vec<Value>, Failure> {
        loop {
            let last = *self.changed.lock().unwrap_or_else(|e| e.into_inner());
            let Some(last) = last else { break };
            let quiet = last + LIST_CHANGED_DEBOUNCE;
            let now = Instant::now();
            if now >= quiet {
                *self.changed.lock().unwrap_or_else(|e| e.into_inner()) = None;
                self.tools = None;
                break;
            }
            wait.pause(quiet - now)?;
        }
        match &self.tools {
            Some(tools) => Ok(tools.clone()),
            None => self.list_tools(wait),
        }
    }

    /// Every page of `tools/list`, all within the catalog `wait`.
    fn list_tools(&mut self, wait: Wait) -> Result<Vec<Value>, Failure> {
        let mut tools = Vec::new();
        let mut read_only = BTreeSet::new();
        let mut params_of = BTreeMap::new();
        let mut listing = Listing::new("tools/list");
        let mut cursor: Option<String> = None;
        loop {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let page = self.request("tools/list", params, wait, Vec::new())?;
            // Every page counts, one without `tools` too.
            let tools_of = page.get("tools").and_then(Value::as_array);
            listing.take(tools_of.map_or(&[][..], Vec::as_slice))?;
            if let Some(items) = tools_of {
                read_only.extend(
                    items
                        .iter()
                        .filter(|tool| tool["annotations"]["readOnlyHint"] == Value::Bool(true))
                        .filter_map(|tool| tool["name"].as_str().map(str::to_owned)),
                );
                for tool in items {
                    if let Some(name) = tool["name"].as_str() {
                        let params = protocol::header_params(&tool["inputSchema"]);
                        if !params.is_empty() {
                            params_of.insert(name.to_owned(), params);
                        }
                    }
                }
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
                    self.params = params_of;
                    self.tools = Some(tools.clone());
                    return Ok(tools);
                }
            }
        }
    }

    /// The `Mcp-Param-*` headers of a call to `tool` (2026-07-28 only).
    fn call_headers(&self, tool: &str, arguments: &Value) -> Vec<(String, String)> {
        match (&self.era, self.params.get(tool)) {
            (Era::Modern, Some(params)) => protocol::param_headers(params, arguments),
            _ => Vec::new(),
        }
    }
}

/// How a negotiation went wrong in a way the caller handles: a stdio server that died
/// on `server/discover` is started again for `initialize` (OpenCode, `client.ts`).
enum Negotiated {
    Done,
    Relaunch,
}

/// One server's secrets: its own, and every OAuth token its connections read or received
/// (`seen`, filled before a token is first sent), sorted again when one is added.
struct ServerMasks {
    secrets: Vec<String>,
    oauth: AuthState,
    masks: redact::Masks,
}

impl ServerMasks {
    fn new(secrets: Vec<String>) -> Self {
        Self {
            masks: redact::Masks::new(&secrets),
            secrets,
            oauth: AuthState::default(),
        }
    }

    /// The masks, with the tokens seen since the last look.
    fn current(&mut self) -> &redact::Masks {
        let seen = self
            .oauth
            .seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let before = self.secrets.len();
        for token in seen {
            if !self.secrets.contains(&token) {
                self.secrets.push(token);
            }
        }
        if self.secrets.len() != before {
            self.masks = redact::Masks::new(&self.secrets);
        }
        &self.masks
    }
}

/// The task's MCP servers and their open connections.
pub struct Hub {
    servers: Vec<ServerSpec>,
    /// Each server's secrets, sorted once ([`ServerMasks`]).
    masks: BTreeMap<String, ServerMasks>,
    /// Shared with its [`Controls`], which end a server nobody calls.
    clients: Clients,
    timeouts: Timeouts,
    tls: Tls,
    /// `None`: stdio servers are refused, nothing could start them.
    launcher: Option<Launcher>,
    /// `None`: no start waits for anybody.
    hold: Option<Hold>,
    /// Servers whose next start the user allowed ([`Hub::approve`]).
    approved: BTreeSet<String>,
    controls: Controls,
    backoff: Backoff,
    /// Where OAuth credentials live; `None`: a 401 is `needs_auth` at once.
    credentials: Option<Arc<dyn CredentialStore>>,
    /// The task's id, sent in each `tools/call`'s `_meta`.
    session: Option<String>,
    /// `None`: a server its client holds cannot be reached.
    holders: Option<Arc<dyn ClientServers>>,
    /// How long `auto` waits for `server/discover` ([`PROBE_TIMEOUT`]).
    probe: Duration,
}

impl Hub {
    /// Creates a task's server catalog and controls. Connections open lazily on demand.
    pub fn new(servers: Vec<ServerSpec>, timeouts: Timeouts) -> Self {
        let masks = servers
            .iter()
            .map(|spec| (spec.name.clone(), ServerMasks::new(spec.secrets.clone())))
            .collect();
        let clients = Clients::default();
        let controls = Controls::new(&servers, &clients);
        Self {
            servers,
            masks,
            clients,
            timeouts,
            tls: Tls::default(),
            launcher: None,
            hold: None,
            approved: BTreeSet::new(),
            controls,
            backoff: Backoff::default(),
            credentials: None,
            session: None,
            holders: None,
            probe: PROBE_TIMEOUT,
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

    /// Which stdio servers never start without [`Hub::approve`]: those whose program the
    /// session could have written, since it runs outside its sandbox.
    pub fn with_hold(mut self, hold: Hold) -> Self {
        self.hold = Some(hold);
        self
    }

    fn held(&self, spec: &ServerSpec) -> bool {
        spec.transport == TransportKind::Stdio && self.hold.as_ref().is_some_and(|hold| hold(spec))
    }

    /// The servers a request to `server` (every one without it) would start now and that
    /// wait for the user's word: not one that runs, is off or may not be tried yet.
    pub fn waiting(&mut self, server: Option<&str>) -> Vec<ServerSpec> {
        self.sweep();
        self.servers
            .iter()
            .filter(|spec| server.is_none_or(|name| spec.name == name))
            .filter(|spec| !self.open_clients().contains_key(&spec.name) && self.held(spec))
            .filter(|spec| self.controls.admit(&spec.name, None).is_ok())
            .cloned()
            .collect()
    }

    /// The user allowed `server` to start: for the next request to it, once.
    pub fn approve(&mut self, server: &str) {
        self.approved.insert(server.to_owned());
    }

    /// Where remote servers' OAuth credentials are read and refreshed.
    pub fn with_credentials(mut self, store: Arc<dyn CredentialStore>) -> Self {
        self.credentials = Some(store);
        self
    }

    /// The task's id, sent with each tool call ([`SESSION_META_KEY`]).
    pub fn with_session(mut self, id: impl Into<String>) -> Self {
        self.session = Some(id.into());
        self
    }

    /// Who answers for the servers a client holds ([`TransportKind::Client`]).
    pub fn with_client_servers(mut self, clients: Arc<dyn ClientServers>) -> Self {
        self.holders = Some(clients);
        self
    }

    /// Whether a client of the harness holds `server` itself: its calls stay on this machine,
    /// in a program the user runs, and its `readOnlyHint` is that program's word.
    pub fn held_by_client(&self, server: &str) -> bool {
        self.servers
            .iter()
            .any(|spec| spec.name == server && spec.transport == TransportKind::Client)
    }

    /// How long `auto` waits for its probe before taking a server for a legacy one;
    /// [`PROBE_TIMEOUT`] unless a test shortens it.
    pub fn with_probe_timeout(mut self, probe: Duration) -> Self {
        self.probe = probe;
        self
    }

    /// The waits before a failed server is tried again ([`Backoff`]).
    pub fn with_backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Configured server declarations, in their original catalog order.
    pub fn servers(&self) -> &[ServerSpec] {
        &self.servers
    }

    /// Whether this hub is still the one for `servers`: the same declarations, none of them cut
    /// since ([`Controls::cut`]). A package removed then installed again declares the same servers,
    /// and they start in a new hub only.
    pub fn serves(&self, servers: &[ServerSpec]) -> bool {
        self.servers == servers && !self.controls.any_cut()
    }

    /// The statuses and switches of this hub's servers, shared with the clients.
    pub fn controls(&self) -> Controls {
        self.controls.clone()
    }

    /// The bounds of `name`: its own phases over the hub's.
    fn bounds(&self, name: &str) -> Timeouts {
        self.servers
            .iter()
            .find(|spec| spec.name == name)
            .map_or(self.timeouts, |spec| spec.timeouts.over(self.timeouts))
    }

    /// Changes of status since the last call (`mcp.status`), for the journal. The
    /// connections of servers turned off are dropped here.
    pub fn take_events(&mut self) -> Vec<HubEvent> {
        self.sweep();
        let mut events = self.controls.take_events();
        for event in &mut events {
            let server = event.payload["server"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if let Some(error) = event.payload["error"].as_str() {
                event.payload["error"] = Value::String(self.mask(&server, error));
            }
        }
        events
    }

    fn open_clients(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Client>> {
        self.clients.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Puts the connection of `name` back once its request is over, unless it was cut meanwhile.
    fn keep(&self, name: &str, client: Client) {
        let mut clients = self.open_clients();
        match client.cut.load(Ordering::SeqCst) {
            false => {
                clients.insert(name.into(), client);
            }
            true => {
                drop(clients);
                stop_aside(client);
            }
        }
    }

    /// Drops the connections of the servers a client turned off, or off then on again, and of
    /// those another client holds now: what they keep of its tools is no longer true.
    fn sweep(&mut self) {
        let mut clients = self.open_clients();
        let over: Vec<String> = clients
            .iter()
            .filter(|(name, client)| !self.controls.live(name) || client.transport.replaced())
            .map(|(name, _)| name.clone())
            .collect();
        for name in over {
            if let Some(client) = clients.remove(&name) {
                self.controls.interrupted(&name);
                stop_aside(client);
            }
        }
    }

    /// Whether the open connection of `name` is to a client that another one replaced.
    fn replaced(&self, name: &str) -> bool {
        let clients = self.open_clients();
        clients
            .get(name)
            .is_some_and(|client| client.transport.replaced())
    }

    fn open(
        &self,
        spec: &ServerSpec,
        wait: Wait,
        auth: &mut Option<Auth>,
        changed: &Changed,
    ) -> Result<Box<dyn Transport>, Failure> {
        let url = || Url::parse(spec.url.as_deref().unwrap_or_default()).map_err(transport);
        Ok(match spec.transport {
            TransportKind::Sse => {
                let mut refreshed = false;
                loop {
                    let token = match auth {
                        Some(auth) => auth.token(wait)?,
                        None => None,
                    };
                    let extra: Vec<(String, String)> = token
                        .map(|t| ("Authorization".to_owned(), format!("Bearer {t}")))
                        .into_iter()
                        .collect();
                    let opened = Sse::connect(
                        &url()?,
                        self.tls.clone(),
                        spec.headers.clone(),
                        &extra,
                        wait,
                        changed.clone(),
                    );
                    match (opened, auth.as_mut()) {
                        (Err(Failure::Http { status: 401, challenge, .. }), Some(auth))
                            if !refreshed =>
                        {
                            auth.unauthorized(challenge.as_deref(), wait)?;
                            refreshed = true;
                        }
                        (Err(Failure::Http { status: 401, .. }), _) => {
                            return Err(Failure::NeedsAuth(
                                "the server asks for authorization (HTTP 401): sign it in from the application (harness_mcp_login)".into(),
                            ))
                        }
                        (opened, _) => break Box::new(opened?),
                    }
                }
            }
            TransportKind::StreamableHttp => Box::new(Streamable {
                url: url()?,
                session: None,
                tls: self.tls.clone(),
                headers: spec.headers.clone(),
                changed: changed.clone(),
            }),
            TransportKind::Stdio => {
                let launcher = self.launcher.as_ref().ok_or_else(|| {
                    Failure::Launch("no launcher: this harness starts no stdio server".into())
                })?;
                let Launch { command, held } = launcher(spec).map_err(Failure::Launch)?;
                // It may have waited: stopped, or cut, meanwhile.
                wait.left()?;
                let server = StdioServer::spawn(command, changed.clone())?;
                drop(held);
                Box::new(server)
            }
            TransportKind::Client => {
                let reached = self.holders.clone().zip(self.session.clone());
                let (clients, session) = reached.ok_or_else(|| {
                    Failure::Launch("no client of this session holds this server".into())
                })?;
                Box::new(held::Held {
                    offer: clients.offer(&spec.name),
                    clients,
                    session,
                    server: spec.name.clone(),
                })
            }
        })
    }

    /// The protocol of `client`, as `spec` asks ([`protocol`]).
    fn negotiate(
        client: &mut Client,
        spec: &ServerSpec,
        wait: Wait,
        probe: Duration,
    ) -> Result<Negotiated, Failure> {
        let pinned = || {
            Failure::Protocol(
                "the server does not offer revision 2026-07-28 (server/discover): set protocol to \"legacy\" or \"auto\"".into(),
            )
        };
        match (spec.protocol.unwrap_or(Protocol::Auto), spec.transport) {
            (Protocol::Legacy, _) | (Protocol::Auto, TransportKind::Sse) => client.initialize(wait)?,
            (Protocol::Revision20260728, TransportKind::Sse) => {
                return Err(Failure::Protocol(
                    "the SSE transport does not carry revision 2026-07-28: set protocol to \"legacy\" or \"auto\"".into(),
                ))
            }
            (Protocol::Revision20260728, _) => match client.discover(wait) {
                Ok(true) => client.era = Era::Modern,
                Ok(false) => return Err(pinned()),
                Err(Failure::Rpc { .. }) => return Err(pinned()),
                Err(other) => return Err(other),
            },
            (Protocol::Auto, kind) => match client.discover(wait.within(probe)) {
                Ok(true) => client.era = Era::Modern,
                // No 2026-07-28, an error answer, no answer in time, or a server error:
                // a legacy server, on what is left of the startup deadline.
                Ok(false) | Err(Failure::Rpc { .. }) | Err(Failure::Timeout(_)) => {
                    client.initialize(wait)?
                }
                Err(Failure::Http { status, .. })
                    if status >= 500 || (status != 403 && status >= 400) =>
                {
                    client.initialize(wait)?
                }
                Err(Failure::Transport(_)) if kind == TransportKind::Stdio => {
                    return Ok(Negotiated::Relaunch)
                }
                Err(other) => return Err(other),
            },
        }
        Ok(Negotiated::Done)
    }

    /// One attempt to connect `spec`, within the startup `wait`. A connection that
    /// failed is stopped aside, so that what it leaves never holds this thread.
    fn attempt(&self, spec: &ServerSpec, wait: Wait) -> Result<Client, Failure> {
        let start = |hub: &Self| -> Result<Client, Failure> {
            let changed = Changed::default();
            let state = hub
                .masks
                .get(&spec.name)
                .map(|m| m.oauth.clone())
                .unwrap_or_default();
            let mut auth = Auth::of(spec, hub.credentials.as_ref(), &hub.tls, state);
            let transport = hub.open(spec, wait, &mut auth, &changed)?;
            let cut = hub.controls.cut_mark(&spec.name);
            let there = hub.controls.busy(&spec.name);
            Ok(Client::new(transport, auth, changed, cut, there))
        };
        let mut client = start(self)?;
        match Self::negotiate(&mut client, spec, wait, self.probe) {
            Ok(Negotiated::Done) => Ok(client),
            Ok(Negotiated::Relaunch) => {
                stop_aside(client);
                let mut client = start(self)?;
                match client.initialize(wait) {
                    Ok(()) => Ok(client),
                    Err(failure) => {
                        stop_aside(client);
                        Err(failure)
                    }
                }
            }
            Err(failure) => {
                stop_aside(client);
                Err(failure)
            }
        }
    }

    /// Opens a connection within one startup deadline; a remote one is tried again
    /// after 250 ms then 1 s on a transient failure, while the deadline holds.
    fn connect(&self, spec: &ServerSpec, stop: Stop) -> Result<Client, Failure> {
        let cut = self.controls.cut_mark(&spec.name);
        let stop = || cut.load(Ordering::SeqCst) || stop();
        let wait = Wait::new(spec.timeouts.over(self.timeouts).startup, &stop);
        let mut retries = CONNECT_RETRIES.iter();
        loop {
            match self.attempt(spec, wait) {
                Err(failure) if spec.transport != TransportKind::Stdio && failure.transient() => {
                    match retries.next() {
                        Some(pause) if wait.left().is_ok_and(|left| left > *pause) => {
                            wait.pause(*pause)?
                        }
                        _ => return Err(failure),
                    }
                }
                other => return other,
            }
        }
    }

    /// The digest of `spec`'s stored credential, if any.
    fn credential(&self, spec: &ServerSpec) -> Option<[u8; 32]> {
        let store = self.credentials.as_ref()?;
        let url = spec.url.as_deref()?;
        oauth::credential_digest(&**store, &credential_reference(spec), url)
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

    fn mask(&mut self, name: &str, text: &str) -> String {
        match self.masks.get_mut(name) {
            Some(masks) => masks.current().text(text).into_owned(),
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
        let remote = spec.transport != TransportKind::Stdio;
        self.sweep();
        let approved = self.approved.remove(name);
        let _busy = self.controls.busy(name);
        let open = self.open_clients().remove(name);
        let mut client = if let Some(client) = open {
            client
        } else {
            self.controls.admit(name, self.credential(&spec))?;
            // Judged again here, past any card: no failure, and its status stays.
            if !approved && self.held(&spec) {
                return Err(format!(
                    "MCP server {name}: not started. It can run this project's code outside the sandbox: the user must allow each start"
                ));
            }
            match self.connect(&spec, stop) {
                // Turned off while it connected: the disconnect wins.
                Ok(client) if !self.controls.connected(name) => {
                    let cut = client.cut.load(Ordering::SeqCst);
                    stop_aside(client);
                    return Err(match cut {
                        true => lifecycle::cut_error(name),
                        false => lifecycle::off_error(name),
                    });
                }
                Ok(client) => client,
                // No failure: its status stays, and the next call connects at once.
                Err(Failure::Interrupted) => return Err(self.interrupted(name)),
                Err(failure) => {
                    let outcome = failure.outcome();
                    let error = format!("MCP server {name}: {}", failure.message());
                    let error = self.mask(name, &error);
                    let credential = self.credential(&spec);
                    return Err(self.controls.failed(
                        name,
                        outcome,
                        remote,
                        &error,
                        credential,
                        &self.backoff,
                    ));
                }
            }
        };
        let result = action(&mut client);
        match result {
            Ok(value) => {
                self.keep(name, client);
                Ok(value)
            }
            // The server's answer to this request: the connection stays, as OpenCode
            // keeps its client after an HTTP error that is no lost session (404, 410).
            Err(failure @ (Failure::Rpc { .. } | Failure::Http { .. }))
                if !matches!(
                    failure,
                    Failure::Http {
                        status: 404 | 410,
                        ..
                    }
                ) =>
            {
                self.keep(name, client);
                let error = format!("MCP server {name}: {}", failure.message());
                Err(self.mask(name, &error))
            }
            Err(Failure::Interrupted) => {
                // The request may still run on the server: its connection is never
                // read again, stopped aside so the caller is not held. No failure: its
                // status goes back to `pending`, and the next call connects at once.
                stop_aside(client);
                self.controls.interrupted(name);
                Err(self.interrupted(name))
            }
            Err(failure) => {
                // Dropping the client stops a stdio process, aside so that the error
                // comes at its deadline; never retried here, since a tool call may not
                // be safe to repeat.
                stop_aside(client);
                let outcome = match failure {
                    Failure::NeedsAuth(_) => Outcome::NeedsAuth,
                    _ => Outcome::Failed,
                };
                let error = format!("MCP server {name}: {}", failure.message());
                let error = self.mask(name, &error);
                let credential = self.credential(&spec);
                Err(self
                    .controls
                    .failed(name, outcome, remote, &error, credential, &self.backoff))
            }
        }
    }

    /// Why a request ended before its answer: the caller stopped it, or its package was removed.
    fn interrupted(&self, name: &str) -> String {
        match self.controls.cut_mark(name).load(Ordering::SeqCst) {
            true => lifecycle::cut_error(name),
            false => format!("MCP server {name}: {INTERRUPTED}"),
        }
    }

    /// `{server: [{name, description, inputSchema}…]}`, or `{server: {"error": …}}`
    /// for a server that cannot be reached. One server asked: its error as `Err`.
    /// Stopped (`stop`), the whole listing ends with [`INTERRUPTED`]. A connection's
    /// listing is kept until the server says its tools changed.
    pub fn tools(&mut self, server: Option<&str>, stop: Stop) -> Result<Value, String> {
        let names: Vec<String> = match server {
            Some(name) => vec![name.to_string()],
            None => self.servers.iter().map(|s| s.name.clone()).collect(),
        };
        let mut listing = serde_json::Map::new();
        for name in names {
            let catalog = self.bounds(&name).catalog;
            let listed = |client: &mut Client| client.tools(Wait::new(catalog, stop));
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
        let listed = |client: &mut Client| {
            client
                .tools(Wait::new(catalog, stop))
                .map(|_| client.read_only.as_ref().is_some_and(|n| n.contains(tool)))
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
        // Decided on the tools of the client that left, this call is not one for the client that came.
        if self.replaced(server) {
            self.sweep();
            return Err(format!(
                "MCP server {server}: another client holds it now, with tools of its own. Nothing was called: list its tools again"
            ));
        }
        let mut params = json!({ "name": tool, "arguments": arguments });
        if let Some(session) = &self.session {
            params["_meta"] = json!({ SESSION_META_KEY: session });
        }
        let bounds = self.bounds(server);
        self.with_client(server, stop, |client| {
            // 2026-07-28: a tool's `Mcp-Param-*` come from its schema, so a connection
            // that has not listed its tools lists them first, within the catalog's bound.
            if client.era == Era::Modern && client.tools.is_none() {
                client.tools(Wait::new(bounds.catalog, stop))?;
            }
            let extra = client.call_headers(tool, &params["arguments"]);
            client.request(
                "tools/call",
                params,
                Wait::new(bounds.execution, stop),
                extra,
            )
        })
        .map(|result| self.masked(server, result))
    }

    /// The `instructions` of each server connected now and not turned off, in the hub's
    /// order, its secrets masked. A server is reached on its first use: one never used yet
    /// has none to give.
    pub fn instructions(&mut self) -> Vec<(String, String)> {
        self.sweep();
        let clients = self.open_clients();
        let found: Vec<(String, String)> = self
            .servers
            .iter()
            .filter_map(|spec| {
                let text = clients.get(&spec.name)?.instructions.clone()?;
                Some((spec.name.clone(), text))
            })
            .collect();
        drop(clients);
        found
            .into_iter()
            .map(|(name, text)| {
                let masked = self.mask(&name, &text);
                (name, masked)
            })
            .collect()
    }

    /// Whether `server` is connected now and announced `capability` (`resources`,
    /// `prompts`) when it connected; nothing is asked of it.
    pub fn offers(&self, server: &str, capability: &str) -> bool {
        self.open_clients()
            .get(server)
            .is_some_and(|client| client.offers(capability))
    }

    /// `{resources, resourceTemplates}` of `server` (`resources/list` and
    /// `resources/templates/list`, every page, within its catalog bound), masked; both
    /// empty, the server not asked, when it did not announce `resources`.
    pub fn resources(&mut self, server: &str, stop: Stop) -> Result<Value, String> {
        let catalog = self.bounds(server).catalog;
        self.with_client(server, stop, |client| {
            if !client.offers("resources") {
                return Ok(json!({ "resources": [], "resourceTemplates": [] }));
            }
            let wait = Wait::new(catalog, stop);
            let resources = client.list_all("resources/list", "resources", wait)?;
            let templates =
                client.list_all("resources/templates/list", "resourceTemplates", wait)?;
            Ok(json!({ "resources": resources, "resourceTemplates": templates }))
        })
        .map(|listing| self.masked(server, listing))
    }

    /// The `resources/read` result of `uri` (`contents`), masked, within the execution
    /// bound; refused unasked when the server did not announce `resources`. Stopped
    /// (`stop`), it ends with [`INTERRUPTED`].
    pub fn read_resource(&mut self, server: &str, uri: &str, stop: Stop) -> Result<Value, String> {
        let execution = self.bounds(server).execution;
        self.with_client(server, stop, |client| {
            client.require("resources", "resources/read")?;
            let params = json!({ "uri": uri });
            client.request(
                "resources/read",
                params,
                Wait::new(execution, stop),
                Vec::new(),
            )
        })
        .map(|result| self.masked(server, result))
    }

    /// `{server: [{name, description, arguments}…]}` (`prompts/list`, every page, within
    /// the catalog bound), or `{server: {"error": …}}` for a server out of reach; one
    /// server asked, its error as `Err`. A server that did not announce `prompts` lists
    /// none and is not asked. Unlike every other listing, the prompts are NOT masked:
    /// their exact names go back to the server; whatever shows them masks them first
    /// ([`Hub::mask_text`]). An error is masked as always.
    pub fn prompts(&mut self, server: Option<&str>, stop: Stop) -> Result<Value, String> {
        let names: Vec<String> = match server {
            Some(name) => vec![name.to_string()],
            None => self.servers.iter().map(|s| s.name.clone()).collect(),
        };
        let mut listing = serde_json::Map::new();
        for name in names {
            let catalog = self.bounds(&name).catalog;
            let listed = |client: &mut Client| match client.offers("prompts") {
                true => client.list_all("prompts/list", "prompts", Wait::new(catalog, stop)),
                false => Ok(Vec::new()),
            };
            let entry = match self.with_client(&name, stop, listed) {
                Ok(prompts) => Value::Array(prompts),
                Err(error) if server.is_some() || stop() => return Err(error),
                Err(error) => json!({ "error": error }),
            };
            listing.insert(name, entry);
        }
        Ok(Value::Object(listing))
    }

    /// `text` with `server`'s secrets masked: what [`Hub::prompts`] leaves to its caller,
    /// which keeps the exact names for the server and shows them masked.
    pub fn mask_text(&mut self, server: &str, text: &str) -> String {
        self.mask(server, text)
    }

    /// The `prompts/get` result of `prompt` with `arguments` (an object of strings),
    /// masked, within the catalog bound (a read of a template, never a tool's work);
    /// refused unasked when the server did not announce `prompts`.
    pub fn prompt(
        &mut self,
        server: &str,
        prompt: &str,
        arguments: Value,
        stop: Stop,
    ) -> Result<Value, String> {
        let catalog = self.bounds(server).catalog;
        self.with_client(server, stop, |client| {
            client.require("prompts", "prompts/get")?;
            let params = json!({ "name": prompt, "arguments": arguments });
            client.request("prompts/get", params, Wait::new(catalog, stop), Vec::new())
        })
        .map(|result| self.masked(server, result))
    }

    fn masked(&mut self, name: &str, mut value: Value) -> Value {
        if let Some(masks) = self.masks.get_mut(name) {
            masks.current().value(&mut value);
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

/// The text of a `prompts/get` result as OpenCode sends it as the user's prompt
/// (`plugin/command.ts`): each message's text part, or the text of its embedded
/// resource, joined by line breaks and trimmed; images, audio and binary resources have
/// no text to give.
pub fn prompt_text(result: &Value) -> String {
    let messages = result.get("messages").and_then(Value::as_array);
    let texts: Vec<&str> = messages
        .into_iter()
        .flatten()
        .map(|message| {
            let content = &message["content"];
            match content["type"].as_str() {
                Some("text") => content["text"].as_str(),
                Some("resource") => content["resource"]["text"].as_str(),
                _ => None,
            }
            .unwrap_or_default()
        })
        .collect();
    texts.join("\n").trim().to_owned()
}

/// What the journal keeps of a `tools/call` result: text cut, binary content
/// reduced to its type and size.
pub fn journal_summary(result: &Value) -> Value {
    let content: Vec<Value> = result
        .get("content")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .map(|item| match item.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = item.get("text").and_then(Value::as_str).unwrap_or("");
                        json!({ "type": "text", "text": journal_cut(text), "bytes": text.len() })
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

/// The first 2000 bytes of `text` the journal keeps, on a character boundary.
fn journal_cut(text: &str) -> &str {
    &text[..text.floor_char_boundary(2000)]
}

/// What the journal keeps of a `resources/read` result: each part's URI and type, its
/// text cut as [`journal_summary`] cuts it, a binary part reduced to its size.
pub fn resource_summary(result: &Value) -> Value {
    let parts = result.get("contents").and_then(Value::as_array);
    let contents: Vec<Value> = parts
        .into_iter()
        .flatten()
        .map(|part| {
            let mut kept = json!({ "uri": part.get("uri"), "mimeType": part.get("mimeType") });
            match (part["text"].as_str(), part["blob"].as_str()) {
                (Some(text), _) => {
                    kept["text"] = json!(journal_cut(text));
                    kept["bytes"] = json!(text.len());
                }
                (None, blob) => kept["bytes"] = json!(blob.map_or(0, str::len)),
            }
            kept
        })
        .collect();
    json!({ "contents": contents })
}

#[cfg(test)]
mod remote_tests;
#[cfg(test)]
mod tests;
