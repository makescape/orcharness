//! The life of each server's connection, as OpenCode keeps it
//! (`packages/core/src/mcp/resilience.ts`, `index.ts`): its [`Status`], and when a failed
//! one may be tried again. Nothing runs in the background: the next call that needs the
//! server reconnects it, once its wait is over.
//!
//! - A server that was connected and dropped (a crash, a broken stream, a call past its
//!   bound) waits 1 s, doubled at each failure up to 10 s ([`Backoff::reconnect`]), with
//!   no limit.
//! - A server that never answered waits 2, 8, 32, 128, 512 then 2048 s, then is given up
//!   for the task ([`Backoff::cold_start`]).
//! - A server that is not there (a URL that answers 404 or 410, a command or folder that
//!   does not exist) is gone: never tried again; nor a remote server that answered its
//!   first start with a refusal, nor one that needs a login (`needs_auth`).
//! - A call interrupted by its caller is no failure: the connection goes, and the next
//!   call opens a new one at once.
//!
//! `harness_mcp_connect` clears all of it for one server of one task, and
//! `harness_mcp_disconnect` turns it off ([`Controls`]); every change of status is an
//! `mcp.status` event for the journal ([`HubEvent`]).
//!
//! A server whose package the user removes is cut ([`Controls::cut`]): a call it runs ends at
//! once, its process stops even if nobody calls it again, and nothing turns it back on. That is
//! not the client's own switch: its package installed again, the server starts in a new hub
//! ([`crate::Hub::serves`]), off only if the client had turned it off.
use crate::{Client, ServerSpec};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// A server's status, as OpenCode names them (`packages/schema/src/mcp.ts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Status {
    /// The transport and protocol handshake are complete.
    Connected,
    /// Not connected yet, or its connection was stopped by its caller: the next call
    /// connects it.
    Pending,
    /// Turned off for this task (`harness_mcp_disconnect`).
    Disabled,
    /// The last attempt to connect or call a server failed.
    Failed {
        /// Redacted diagnostic from the latest failure.
        error: String,
    },
    /// Its server wants a login that no stored credential answers: only an explicit
    /// login (`harness_mcp_login`) helps, never a connection.
    NeedsAuth {
        /// Redacted reason a login is required.
        error: String,
    },
}

impl Status {
    /// Serializes the status for the journal and protocol responses.
    pub fn view(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// The two waits of [`resilience.ts`](self). Tests shorten them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backoff {
    /// After a drop: this, doubled at each failure, up to [`Backoff::reconnect_max`].
    pub reconnect: Duration,
    /// Longest delay between attempts to restore an established connection.
    pub reconnect_max: Duration,
    /// A server that never answered: one wait per failure, then given up.
    pub cold_start: Vec<Duration>,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            reconnect: Duration::from_secs(1),
            reconnect_max: Duration::from_secs(10),
            cold_start: [2, 8, 32, 128, 512, 2048].map(Duration::from_secs).to_vec(),
        }
    }
}

impl Backoff {
    fn after_drop(&self, failures: u32) -> Duration {
        let doubled = self
            .reconnect
            .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1)));
        doubled.min(self.reconnect_max)
    }

    fn cold(&self, failures: u32) -> Option<Duration> {
        self.cold_start
            .get(failures.saturating_sub(1) as usize)
            .copied()
    }
}

/// How a connection attempt or a call failed, for what comes next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// It may work later: a backoff.
    Failed,
    /// Not there: never again.
    Gone,
    /// The server answered with a refusal: a remote one that never connected is not
    /// tried again.
    Refused,
    NeedsAuth,
}

/// Something the harness journals for the task: `mcp.status`.
#[derive(Debug, Clone, PartialEq)]
pub struct HubEvent {
    /// Journal event name, `mcp.status`.
    pub kind: &'static str,
    /// Server identity and its serialized, redacted status.
    pub payload: Value,
}

#[derive(Debug, Clone)]
struct Health {
    status: Status,
    failures: u32,
    /// `None` after a failure: never again (gone, refused, given up).
    retry_at: Option<Instant>,
    connected_once: bool,
    off: bool,
    /// The stored credential a `needs_auth` saw (its digest): a new one, after a login,
    /// lets the next call connect.
    seen_credential: Option<[u8; 32]>,
    /// Its package is being removed: read by every wait on it.
    cut: Arc<AtomicBool>,
    /// Requests on it now, a connection being opened included.
    busy: usize,
}

/// The open connections of a hub, by server. One that serves a request is not there.
pub(crate) type Clients = Arc<Mutex<BTreeMap<String, Client>>>;

impl Default for Health {
    fn default() -> Self {
        Self {
            status: Status::Pending,
            failures: 0,
            retry_at: None,
            connected_once: false,
            off: false,
            seen_credential: None,
            cut: Arc::default(),
            busy: 0,
        }
    }
}

#[derive(Default)]
struct Board {
    /// The hub's servers, for a client that logs one in from its task.
    servers: Vec<ServerSpec>,
    order: Vec<String>,
    health: BTreeMap<String, Health>,
    events: Vec<HubEvent>,
    /// The hub's own: a cut reaches a server nobody calls.
    clients: Weak<Mutex<BTreeMap<String, Client>>>,
}

impl Board {
    /// `server`'s status, an event when it changed, or always when `failed`: each
    /// failure is journaled with its wait.
    fn set(&mut self, server: &str, status: Status, retry_in: Option<Duration>) {
        let health = self.health.entry(server.into()).or_default();
        let failed = matches!(status, Status::Failed { .. });
        if health.status == status && !failed {
            return;
        }
        health.status = status.clone();
        let mut payload = json!({ "server": server });
        if let Value::Object(fields) = status.view() {
            payload.as_object_mut().expect("object").extend(fields);
        }
        if let Some(retry_in) = retry_in {
            payload["retryInMs"] = json!(retry_in.as_millis() as u64);
        }
        self.events.push(HubEvent {
            kind: "mcp.status",
            payload,
        });
    }
}

/// Why no call reaches `server`: a client turned it off for the task.
pub(crate) fn off_error(server: &str) -> String {
    format!("MCP server {server}: turned off for this task (harness_mcp_connect turns it back on)")
}

/// Why no call reaches `server` any more: its package was removed.
pub(crate) fn cut_error(server: &str) -> String {
    format!("MCP server {server}: removed, so its calls end here and it does not start again")
}

/// A request on a server, until it is dropped.
pub(crate) struct Busy {
    board: Arc<Mutex<Board>>,
    server: String,
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut board = self.board.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(health) = board.health.get_mut(&self.server) {
            health.busy = health.busy.saturating_sub(1);
        }
    }
}

/// [`Controls`] that end with their hub.
#[derive(Clone, Default)]
pub struct WeakControls(Weak<Mutex<Board>>);

impl WeakControls {
    /// Gets the controls while the hub still owns them.
    pub fn upgrade(&self) -> Option<Controls> {
        self.0.upgrade().map(Controls)
    }
}

/// The statuses of a hub's servers and the switches a client turns from outside the
/// task (`harness_mcp_connect`, `harness_mcp_disconnect`): shared with the hub, which
/// reads them on its next use.
#[derive(Clone, Default)]
pub struct Controls(Arc<Mutex<Board>>);

impl Controls {
    pub(crate) fn new(servers: &[ServerSpec], clients: &Clients) -> Self {
        let mut board = Board {
            servers: servers.to_vec(),
            clients: Arc::downgrade(clients),
            ..Board::default()
        };
        for server in servers {
            board.health.insert(server.name.clone(), Health::default());
            board.order.push(server.name.clone());
        }
        Self(Arc::new(Mutex::new(board)))
    }

    /// A handle that does not keep the hub's state alive: gone with the hub.
    pub fn downgrade(&self) -> WeakControls {
        WeakControls(Arc::downgrade(&self.0))
    }

    /// The hub's server named `name`.
    pub fn server(&self, name: &str) -> Option<ServerSpec> {
        self.board()
            .servers
            .iter()
            .find(|s| s.name == name)
            .cloned()
    }

    fn board(&self) -> MutexGuard<'_, Board> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Each server's status, in the hub's order.
    pub fn statuses(&self) -> Vec<(String, Status)> {
        let board = self.board();
        board
            .order
            .iter()
            .map(|name| {
                let status = board.health.get(name).map(|h| h.status.clone());
                (name.clone(), status.unwrap_or(Status::Pending))
            })
            .collect()
    }

    /// Looks up the current status by configured server name.
    pub fn status(&self, server: &str) -> Option<Status> {
        self.board().health.get(server).map(|h| h.status.clone())
    }

    /// Turns `server` off for this task: its connection is dropped on the hub's next use.
    pub fn disconnect(&self, server: &str) -> Result<Status, String> {
        let mut board = self.board();
        let health = board
            .health
            .get_mut(server)
            .ok_or_else(|| format!("no server {server} in this task"))?;
        health.off = true;
        board.set(server, Status::Disabled, None);
        Ok(Status::Disabled)
    }

    /// The servers declared under `scope` ([`ServerSpec::credential_scope`]).
    pub fn of_scope(&self, scope: &str) -> Vec<String> {
        let board = self.board();
        let own = board.servers.iter().filter(|s| s.credential_scope == scope);
        own.map(|server| server.name.clone()).collect()
    }

    /// Ends `server` for good: the request it serves fails now, its connection closes now, idle
    /// or not, and nothing connects it again. [`Controls::gone`] says when that is done.
    pub fn cut(&self, server: &str) {
        let clients = {
            let mut board = self.board();
            let Some(health) = board.health.get_mut(server) else {
                return;
            };
            health.cut.store(true, Ordering::SeqCst);
            board.set(server, Status::Disabled, None);
            board.clients.upgrade()
        };
        // Taken after the mark: a request that ends meanwhile sees it and puts nothing back.
        let idle = clients.and_then(|clients| {
            let mut clients = clients.lock().unwrap_or_else(|e| e.into_inner());
            clients.remove(server)
        });
        if let Some(client) = idle {
            crate::stop_aside(client);
        }
    }

    /// Whether nothing of `server` is left in this hub: its last connection is stopping aside
    /// ([`crate::finish_cleanups`]) or stopped.
    pub fn gone(&self, server: &str) -> bool {
        let (busy, clients) = {
            let board = self.board();
            let busy = board.health.get(server).is_some_and(|h| h.busy > 0);
            (busy, board.clients.upgrade())
        };
        let open = clients.is_some_and(|clients| {
            let clients = clients.lock().unwrap_or_else(|e| e.into_inner());
            clients.contains_key(server)
        });
        !busy && !open
    }

    /// The mark every wait on `server` reads.
    pub(crate) fn cut_mark(&self, server: &str) -> Arc<AtomicBool> {
        let board = self.board();
        board
            .health
            .get(server)
            .map(|h| h.cut.clone())
            .unwrap_or_default()
    }

    pub(crate) fn busy(&self, server: &str) -> Busy {
        if let Some(health) = self.board().health.get_mut(server) {
            health.busy += 1;
        }
        Busy {
            board: self.0.clone(),
            server: server.to_owned(),
        }
    }

    /// Whether a server of this hub was cut: it never starts again in it.
    pub(crate) fn any_cut(&self) -> bool {
        let board = self.board();
        let mut each = board.health.values();
        each.any(|health| health.cut.load(Ordering::SeqCst))
    }

    /// The servers a client turned off, in the hub's order; not those whose package was removed.
    pub fn turned_off(&self) -> Vec<String> {
        let board = self.board();
        board
            .order
            .iter()
            .filter(|name| board.health.get(*name).is_some_and(|h| h.off))
            .cloned()
            .collect()
    }

    /// The task's hub built again (its servers changed): those of `servers` it still has
    /// stay off, `disabled` with no new event (their change was journaled already).
    pub fn keep_off(&self, servers: &[String]) {
        let mut board = self.board();
        for server in servers {
            if let Some(health) = board.health.get_mut(server) {
                health.off = true;
                health.status = Status::Disabled;
            }
        }
    }

    /// Turns `server` on again and forgets its failures and backoff: the next call
    /// connects it at once. A server that needs a login still needs it.
    pub fn connect(&self, server: &str) -> Result<Status, String> {
        let mut board = self.board();
        let health = board
            .health
            .get_mut(server)
            .ok_or_else(|| format!("no server {server} in this task"))?;
        if health.cut.load(Ordering::SeqCst) {
            return Err(cut_error(server));
        }
        health.off = false;
        health.failures = 0;
        health.retry_at = None;
        let status = match &health.status {
            Status::Connected => Status::Connected,
            Status::NeedsAuth { .. } => {
                // Its digest forgotten: the next call tries the stored credential again.
                health.seen_credential = None;
                Status::Pending
            }
            _ => Status::Pending,
        };
        board.set(server, status.clone(), None);
        Ok(status)
    }

    pub(crate) fn take_events(&self) -> Vec<HubEvent> {
        std::mem::take(&mut self.board().events)
    }

    /// Whether a connection of `server` may still serve: on, and `connected`. One turned
    /// off, or off then on again before the hub's next use (its status no longer
    /// `connected`), is dropped, so the next use opens a new one and says so.
    pub(crate) fn live(&self, server: &str) -> bool {
        self.board()
            .health
            .get(server)
            .is_some_and(|h| !h.off && h.status == Status::Connected)
    }

    /// Why the next call may not connect `server` now: off, waiting for its backoff,
    /// given up, or waiting for a login (unless the stored credential changed since,
    /// `credential` being its digest now).
    pub(crate) fn admit(&self, server: &str, credential: Option<[u8; 32]>) -> Result<(), String> {
        let board = self.board();
        let Some(health) = board.health.get(server) else {
            return Ok(());
        };
        if health.cut.load(Ordering::SeqCst) {
            return Err(cut_error(server));
        }
        if health.off {
            return Err(off_error(server));
        }
        match &health.status {
            Status::Failed { error } => match health.retry_at {
                Some(at) => {
                    let left = at.saturating_duration_since(Instant::now());
                    match left.is_zero() {
                        true => Ok(()),
                        false => Err(format!(
                            "{error}; next try possible in {} s",
                            left.as_secs_f64().ceil() as u64
                        )),
                    }
                }
                None => Err(format!("{error}; no more tries for this task")),
            },
            Status::NeedsAuth { error } => match credential {
                Some(digest) if health.seen_credential != Some(digest) => Ok(()),
                _ => Err(error.clone()),
            },
            _ => Ok(()),
        }
    }

    /// `server` connected: whether it is still on. A client that turned it off while it
    /// connected wins, as a removal does: its status stays `disabled`, and the caller drops the
    /// connection.
    pub(crate) fn connected(&self, server: &str) -> bool {
        let mut board = self.board();
        let health = board.health.entry(server.into()).or_default();
        if health.off || health.cut.load(Ordering::SeqCst) {
            return false;
        }
        health.failures = 0;
        health.retry_at = None;
        health.connected_once = true;
        health.seen_credential = None;
        board.set(server, Status::Connected, None);
        true
    }

    /// The connection of `server` was dropped by a stop, not a failure: `pending` again
    /// (nothing counted), so no status says `connected` without a connection.
    pub(crate) fn interrupted(&self, server: &str) {
        let mut board = self.board();
        if board
            .health
            .get(server)
            .is_some_and(|h| h.status == Status::Connected)
        {
            board.set(server, Status::Pending, None);
        }
    }

    /// A connection attempt (`connected` false) or a call on a connection failed with
    /// `error`; `remote` for SSE and HTTP. Returns what the caller is told after it.
    pub(crate) fn failed(
        &self,
        server: &str,
        outcome: Outcome,
        remote: bool,
        error: &str,
        credential: Option<[u8; 32]>,
        backoff: &Backoff,
    ) -> String {
        let mut board = self.board();
        let health = board.health.entry(server.into()).or_default();
        if outcome == Outcome::NeedsAuth {
            health.seen_credential = credential;
            health.retry_at = None;
            board.set(
                server,
                Status::NeedsAuth {
                    error: error.into(),
                },
                None,
            );
            return error.to_owned();
        }
        health.failures += 1;
        let wait = match outcome {
            Outcome::Gone => None,
            _ if health.connected_once => Some(backoff.after_drop(health.failures)),
            Outcome::Refused if remote => None,
            _ => backoff.cold(health.failures),
        };
        health.retry_at = wait.map(|wait| Instant::now() + wait);
        board.set(
            server,
            Status::Failed {
                error: error.into(),
            },
            wait,
        );
        match wait {
            Some(wait) => format!(
                "{error}; next try at the next call, in {} s at the earliest",
                wait.as_secs_f64().ceil() as u64
            ),
            None => format!("{error}; no more tries for this task"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_two_ladders_are_opencode_s() {
        let backoff = Backoff::default();
        let drops: Vec<u64> = (1..=6).map(|f| backoff.after_drop(f).as_secs()).collect();
        assert_eq!(drops, [1, 2, 4, 8, 10, 10]);
        let cold: Vec<Option<u64>> = (1..=7)
            .map(|f| backoff.cold(f).map(|d| d.as_secs()))
            .collect();
        assert_eq!(
            cold,
            [
                Some(2),
                Some(8),
                Some(32),
                Some(128),
                Some(512),
                Some(2048),
                None
            ]
        );
    }
}
