//! MCP servers the client holds itself ([`ClientServers`]): Inser's
//! browser, which no process of this host could drive. A connection offers its servers
//! (`harness_mcp_serve`, as to orcharness-bash), gets each request as an `mcpRequest` event
//! and answers it (`harness_mcp_reply`). One connection holds them at a time, the last that
//! offered some; what it was asked ends with it, and nothing is ever asked twice.
use orcharness_kernel_core::mcp::{valid_server_name, ClientServers};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// How often a wait looks at the caller's stop and at the client's connection.
const POLL: Duration = Duration::from_millis(50);
const MAX_SERVERS: usize = 8;
const GONE: &str = "the client that holds this server is gone: nothing was called again";

type Send = Box<dyn Fn(Value) -> bool + std::marker::Send + Sync>;

struct Holder {
    names: Vec<String>,
    send: Send,
    disconnected: Arc<AtomicBool>,
}

impl Holder {
    fn here(&self) -> bool {
        !self.disconnected.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct State {
    holder: Option<Arc<Holder>>,
    asked: u64,
    waiting: HashMap<u64, Sender<Result<Value, String>>>,
}

/// The connection that holds servers, and what it was asked.
#[derive(Default)]
pub(crate) struct Registry(Mutex<State>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Serve {
    servers: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    id: u64,
    result: Option<Value>,
    error: Option<String>,
}

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Registry").field(&self.names()).finish()
    }
}

impl Registry {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `harness_mcp_serve`: this connection holds `servers` from now on, none when empty.
    pub(crate) fn serve(
        &self,
        params: Value,
        send: impl Fn(Value) -> bool + std::marker::Send + Sync + 'static,
        disconnected: Arc<AtomicBool>,
    ) -> Result<Value, String> {
        let Serve { servers: mut names } =
            serde_json::from_value(params).map_err(crate::rpc::invalid_params)?;
        if names.len() > MAX_SERVERS {
            return Err(format!("{MAX_SERVERS} servers at most"));
        }
        if let Some(name) = names.iter().find(|n| !valid_server_name(n)) {
            return Err(format!("invalid server name {name:?}"));
        }
        names.sort_unstable();
        names.dedup();
        let mut state = self.state();
        // What another connection was asked is its own to answer: it waits for that one.
        state.holder = (!names.is_empty()).then(|| {
            Arc::new(Holder {
                names,
                send: Box::new(send),
                disconnected,
            })
        });
        Ok(json!({ "protocol": 1 }))
    }

    /// `harness_mcp_reply`: the answer to one request. A late one is dropped.
    pub(crate) fn reply(&self, params: Value) -> Result<Value, String> {
        let reply: Reply = serde_json::from_value(params).map_err(crate::rpc::invalid_params)?;
        let waiting = self.state().waiting.remove(&reply.id);
        if let Some(waiting) = waiting {
            let _ = waiting.send(match reply.error {
                Some(error) => Err(error),
                None => Ok(reply.result.unwrap_or(Value::Null)),
            });
        }
        Ok(Value::Null)
    }
}

impl ClientServers for Registry {
    fn names(&self) -> Vec<String> {
        let state = self.state();
        let here = state.holder.as_ref().filter(|holder| holder.here());
        here.map(|holder| holder.names.clone()).unwrap_or_default()
    }

    fn ask(&self, mut request: Value, gone: &dyn Fn() -> bool) -> Result<Value, String> {
        let (answered, answer) = channel();
        let (id, holder) = {
            let mut state = self.state();
            let server = request["server"].as_str().unwrap_or_default();
            let holder = state.holder.clone();
            let holder = holder.filter(|h| h.here() && h.names.iter().any(|name| name == server));
            let holder = holder.ok_or("no client holds this server any more")?;
            state.asked += 1;
            let id = state.asked;
            state.waiting.insert(id, answered);
            (id, holder)
        };
        let session = request["session"].clone();
        request["call"] = json!(id.to_string());
        let event =
            |id: u64, request: Value| json!({ "type": "mcpRequest", "id": id, "request": request });
        if !(holder.send)(event(id, request)) {
            self.state().waiting.remove(&id);
            return Err(GONE.into());
        }
        let why = loop {
            match answer.recv_timeout(POLL) {
                Ok(answer) => return answer,
                Err(RecvTimeoutError::Disconnected) => break GONE,
                Err(RecvTimeoutError::Timeout) if !holder.here() => break GONE,
                Err(RecvTimeoutError::Timeout) if gone() => break "stopped before its answer",
                Err(RecvTimeoutError::Timeout) => {}
            }
        };
        let mut state = self.state();
        state.waiting.remove(&id);
        state.asked += 1;
        let cancel = event(
            state.asked,
            json!({ "op": "cancel", "session": session, "call": id.to_string() }),
        );
        drop(state);
        (holder.send)(cancel);
        Err(why.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::Receiver;

    fn held() -> (Arc<Registry>, Receiver<Value>, Arc<AtomicBool>) {
        let registry = Arc::new(Registry::default());
        let (sent, events) = channel();
        let sent = Mutex::new(sent);
        let left = Arc::new(AtomicBool::new(false));
        let send = move |event| sent.lock().unwrap().send(event).is_ok();
        let offered = json!({ "servers": ["window", "browser", "window"] });
        registry.serve(offered, send, left.clone()).unwrap();
        (registry, events, left)
    }

    fn call() -> Value {
        json!({ "op": "call", "session": "s1", "server": "browser", "tool": "click" })
    }

    #[test]
    fn a_request_goes_to_the_connection_that_holds_the_server_and_its_answer_comes_back() {
        let (registry, events, _) = held();
        assert_eq!(registry.names(), ["browser", "window"]);
        let asking = registry.clone();
        let asked = std::thread::spawn(move || asking.ask(call(), &|| false));
        let event = events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(event["type"], "mcpRequest");
        assert_eq!(event["request"]["tool"], "click");
        assert_eq!(event["request"]["call"], event["id"].to_string());
        registry
            .reply(json!({ "id": event["id"], "result": {"content": []} }))
            .unwrap();
        assert_eq!(asked.join().unwrap(), Ok(json!({"content": []})));
        // The same answer again changes nothing.
        registry
            .reply(json!({ "id": event["id"], "error": "late" }))
            .unwrap();
    }

    #[test]
    fn a_stop_cancels_the_request_and_a_client_that_leaves_ends_it() {
        let (registry, events, left) = held();
        let error = registry.ask(call(), &|| true).unwrap_err();
        assert!(error.contains("stopped"), "{error}");
        let asked = events.try_recv().unwrap();
        let cancelled = events.try_recv().unwrap();
        assert_eq!(cancelled["request"]["op"], "cancel");
        assert_eq!(cancelled["request"]["call"], asked["request"]["call"]);

        let asking = registry.clone();
        let asked = std::thread::spawn(move || asking.ask(call(), &|| false));
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        left.store(true, Ordering::SeqCst);
        assert_eq!(asked.join().unwrap(), Err(GONE.into()));
        assert!(registry.names().is_empty(), "nothing is offered any more");
        assert!(registry.ask(call(), &|| false).is_err());
    }

    #[test]
    fn a_connection_can_stop_offering_and_odd_names_are_refused() {
        let (registry, _events, left) = held();
        for odd in [
            json!({"servers": ["a b"]}),
            json!({"servers": "x"}),
            json!({}),
        ] {
            assert!(registry.serve(odd, |_| true, left.clone()).is_err());
        }
        assert_eq!(registry.names().len(), 2, "a refused offer changes nothing");
        registry
            .serve(json!({ "servers": [] }), |_| true, left)
            .unwrap();
        assert!(registry.names().is_empty());
    }
}
