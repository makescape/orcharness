//! `harness_mcp_gateway`: the MCP servers of a session another harness runs on this machine
//! (orcharness-bash, through the client that started both). That harness asks the user before a
//! call; this host keeps the servers, their credentials and the user's permission rules. The
//! notes kept between sessions reach that harness here too (`memory`, core `harness::memory`).
use crate::HarnessHost;
use orcharness_kernel_core::harness::memory::{Proposal, Received, SessionNotes};
use orcharness_kernel_core::harness::{McpGateway, RulesFor};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A session unused this long gives its servers back when another one opens.
const IDLE: Duration = Duration::from_secs(30 * 60);
const MAX_SESSIONS: usize = 16;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
enum Op {
    /// The servers of the session, read again: none is reached.
    Servers {
        session: String,
        folder: PathBuf,
        engine: String,
    },
    ///
    /// These three answer `{"needsStart": …}` instead when the server would start and can run
    /// the project's code: the other harness asks the user, then asks again with `start`.
    Tools {
        session: String,
        call: String,
        server: String,
        #[serde(default)]
        start: bool,
    },
    Decide {
        session: String,
        call: String,
        server: String,
        tool: String,
        #[serde(default)]
        start: bool,
    },
    Call {
        session: String,
        call: String,
        server: String,
        tool: String,
        arguments: Value,
        #[serde(default)]
        start: bool,
    },
    /// Ends the call `call` as a stop does: it is never replayed.
    Cancel {
        session: String,
        call: String,
    },
    Close {
        session: String,
    },
    /// The notes to put before the next message of a session whose conversation holds `held`;
    /// `whole`: it is new or was reduced. No server is listed first.
    #[serde(rename_all = "camelCase")]
    Memory {
        session: String,
        engine: String,
        /// None: a session without a project.
        #[serde(default)]
        folder: Option<PathBuf>,
        #[serde(default)]
        held: Vec<Received>,
        #[serde(default)]
        whole: bool,
    },
    /// A note the agent of a session proposes: kept apart until the user decides.
    #[serde(rename_all = "camelCase")]
    MemoryPropose {
        session: String,
        engine: String,
        turn: u32,
        text: String,
        #[serde(default)]
        folder: Option<PathBuf>,
        /// For every project of the user.
        #[serde(default)]
        user: bool,
        #[serde(default)]
        replaces: Option<String>,
    },
}

/// The harness that asks through this gateway.
const BASH: &str = "bash";

struct Session {
    gateway: Mutex<McpGateway>,
    /// The calls running or waiting for their turn, and the request to stop each.
    calls: Mutex<HashMap<String, Arc<AtomicBool>>>,
    used: Mutex<Instant>,
}

#[derive(Default)]
pub(crate) struct Sessions(Mutex<HashMap<String, Arc<Session>>>);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Sessions {
    fn get(&self, session: &str) -> Result<Arc<Session>, String> {
        let found = lock(&self.0).get(session).cloned();
        found.ok_or_else(|| "unknown MCP session: list its servers first".into())
    }

    fn open(&self, session: &str, fresh: McpGateway) -> Arc<Session> {
        let mut sessions = lock(&self.0);
        if let Some(open) = sessions.get(session) {
            *lock(&open.used) = Instant::now();
            let open = Arc::clone(open);
            drop(sessions);
            lock(&open.gateway).refresh(fresh);
            return open;
        }
        let idle = |s: &Session| lock(&s.calls).is_empty().then(|| lock(&s.used).elapsed());
        sessions.retain(|_, s| idle(s).is_none_or(|since| since < IDLE));
        while sessions.len() >= MAX_SESSIONS {
            let oldest = sessions.iter().filter_map(|(id, s)| Some((idle(s)?, id)));
            let Some(id) = oldest.max().map(|(_, id)| id.clone()) else {
                break;
            };
            sessions.remove(&id);
        }
        let opened = Arc::new(Session {
            gateway: Mutex::new(fresh),
            calls: Mutex::default(),
            used: Mutex::new(Instant::now()),
        });
        sessions.insert(session.to_owned(), Arc::clone(&opened));
        opened
    }
}

impl Session {
    /// One call at a time, as a task's. It ends when it is cancelled or its client leaves.
    fn run<T>(
        &self,
        call: String,
        disconnected: Option<Arc<AtomicBool>>,
        work: impl FnOnce(&mut McpGateway, &dyn Fn() -> bool) -> Result<T, String>,
    ) -> Result<T, String> {
        let stop = Arc::new(AtomicBool::new(false));
        if lock(&self.calls).contains_key(&call) {
            return Err("this MCP call is already running".into());
        }
        lock(&self.calls).insert(call.clone(), Arc::clone(&stop));
        let stopped = || {
            stop.load(Ordering::SeqCst)
                || disconnected
                    .as_ref()
                    .is_some_and(|gone| gone.load(Ordering::SeqCst))
        };
        let result = {
            let mut gateway = lock(&self.gateway);
            match stopped() {
                true => Err("cancelled".into()),
                false => work(&mut gateway, &stopped),
            }
        };
        lock(&self.calls).remove(&call);
        *lock(&self.used) = Instant::now();
        result
    }
}

/// `work` on `server`, or what the user must allow before it starts; `start`: they did.
fn started(
    gateway: &mut McpGateway,
    server: &str,
    start: bool,
    work: impl FnOnce(&mut McpGateway) -> Result<Value, String>,
) -> Result<Value, String> {
    match gateway.start_needed(server) {
        Some(needed) if !start => return Ok(json!({ "needsStart": needed })),
        Some(_) => gateway.approve_start(server),
        None => {}
    }
    work(gateway)
}

/// Names another harness gives, as the journal keeps them.
fn named(names: &[&str]) -> Result<(), String> {
    let fine = |name: &&str| {
        (1..=200).contains(&name.len()) && !name.chars().any(|c| c.is_control() || c == ' ')
    };
    match names.iter().all(fine) {
        true => Ok(()),
        false => Err("invalid session or engine".into()),
    }
}

pub(crate) fn rpc(
    host: &HarnessHost,
    params: &Value,
    disconnected: Option<Arc<AtomicBool>>,
) -> Result<Value, String> {
    let op: Op = serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
    let ready = host.ready_ref()?;
    let sessions = &ready.gateways;
    match op {
        Op::Servers {
            session,
            folder,
            engine,
        } => {
            if session.is_empty() || session.len() > 200 || !folder.is_absolute() {
                return Err("invalid session or folder".into());
            }
            let engine = RulesFor::of(host.engine_named(&engine)?.id());
            let fresh = ready
                .harness
                .mcp_gateway(&folder, engine, &session)
                .map_err(|e| e.to_string())?;
            let open = sessions.open(&session, fresh);
            let gateway = lock(&open.gateway);
            Ok(json!({ "servers": gateway.servers(), "untrusted": gateway.untrusted() }))
        }
        Op::Tools {
            session,
            call,
            server,
            start,
        } => sessions
            .get(&session)?
            .run(call, disconnected, |gateway, stop| {
                started(gateway, &server, start, |gateway| {
                    gateway.tools(&server, stop)
                })
            }),
        Op::Decide {
            session,
            call,
            server,
            tool,
            start,
        } => sessions
            .get(&session)?
            .run(call, disconnected, |gateway, stop| {
                started(gateway, &server, start, |gateway| {
                    let decided = gateway.decide(&server, &tool, stop)?;
                    serde_json::to_value(decided).map_err(|e| e.to_string())
                })
            }),
        Op::Call {
            session,
            call,
            server,
            tool,
            arguments,
            start,
        } => {
            if !arguments.is_object() {
                return Err("the arguments of an MCP tool are a JSON object".into());
            }
            sessions
                .get(&session)?
                .run(call, disconnected, |gateway, stop| {
                    started(gateway, &server, start, |gateway| {
                        gateway.call(&server, &tool, arguments, stop)
                    })
                })
        }
        Op::Cancel { session, call } => {
            let open = sessions.get(&session)?;
            let calls = lock(&open.calls);
            let running = calls.get(&call);
            if let Some(stop) = running {
                stop.store(true, Ordering::SeqCst);
            }
            Ok(json!(running.is_some()))
        }
        Op::Close { session } => Ok(json!(lock(&sessions.0).remove(&session).is_some())),
        Op::Memory {
            session,
            engine,
            folder,
            held,
            whole,
        } => {
            named(&[&session, &engine])?;
            let served = ready.harness.memory_serve(SessionNotes {
                harness: BASH,
                session: &session,
                engine: &engine,
                folder: folder.as_deref(),
                held,
                whole,
            });
            Ok(match served.map_err(|e| e.to_string())? {
                None => json!({ "enabled": false }),
                Some(served) => json!({
                    "enabled": true, "block": served.block, "notes": served.notes,
                    "added": served.added, "withdrawn": served.withdrawn,
                }),
            })
        }
        Op::MemoryPropose {
            session,
            engine,
            turn,
            text,
            folder,
            user,
            replaces,
        } => {
            named(&[&session, &engine])?;
            let proposed = ready.harness.memory_propose(Proposal {
                harness: BASH,
                session: &session,
                engine: &engine,
                turn,
                folder: folder.as_deref(),
                text: &text,
                user,
                replaces: replaces.as_deref(),
                // That harness does not record what its commands read.
                sources: Vec::new(),
                sources_known: false,
            });
            let proposed = proposed.map_err(|e| e.to_string())?;
            Ok(json!({
                "id": proposed.id, "version": proposed.version, "new": proposed.new,
                "state": if proposed.waits { "proposed" } else { "kept" },
            }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_opened_by_listing_its_servers_and_closed_once() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("work");
        std::fs::create_dir(&folder).unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let call = |params: Value| rpc(&host, &params, None);
        let tools = json!({ "op": "tools", "session": "s", "call": "1", "server": "x" });
        assert!(call(tools.clone())
            .unwrap_err()
            .contains("list its servers"));
        let servers =
            json!({ "op": "servers", "session": "s", "folder": folder, "engine": "grok" });
        let listed = call(servers.clone()).unwrap();
        assert_eq!(listed["untrusted"], false);
        assert!(listed["servers"].is_array());
        assert!(call(tools).unwrap_err().contains("no MCP server"));
        // The call is over: nothing to cancel, and its number may serve again.
        let cancel = json!({ "op": "cancel", "session": "s", "call": "1" });
        assert_eq!(call(cancel).unwrap(), false);
        let wrong = json!({ "op": "call", "session": "s", "call": "2", "server": "x", "tool": "t", "arguments": [] });
        assert!(call(wrong).unwrap_err().contains("JSON object"));
        for refused in [
            json!({ "op": "servers", "session": "s", "folder": "relative", "engine": "grok" }),
            json!({ "op": "servers", "session": "s", "folder": folder, "engine": "nobody" }),
            json!({ "op": "other" }),
        ] {
            assert!(call(refused).is_err());
        }
        let close = json!({ "op": "close", "session": "s" });
        assert_eq!(call(close.clone()).unwrap(), true);
        assert_eq!(call(close).unwrap(), false);
    }
}
