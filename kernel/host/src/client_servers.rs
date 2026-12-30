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
    /// Its number among the offers made so far: what a connection to its servers is tied to.
    offer: u64,
    names: Vec<String>,
    send: Send,
    disconnected: Arc<AtomicBool>,
}

impl Holder {
    fn here(&self) -> bool {
        !self.disconnected.load(Ordering::SeqCst)
    }

    fn holds(&self, server: &str) -> bool {
        self.here() && self.names.iter().any(|name| name == server)
    }
}

#[derive(Default)]
struct State {
    holder: Option<Arc<Holder>>,
    offers: u64,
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
        // Read once its connection ended, an offer holds nothing, nor takes the place of a newer one.
        if disconnected.load(Ordering::SeqCst) {
            return Err(GONE.into());
        }
        state.offers += 1;
        let offer = state.offers;
        // What another connection was asked is its own to answer: it waits for that one.
        state.holder = (!names.is_empty()).then(|| {
            Arc::new(Holder {
                offer,
                names,
                send: Box::new(send),
                disconnected,
            })
        });
        Ok(json!({ "protocol": 1 }))
    }

    /// The connection `disconnected` marks is over: it holds nothing any more, and its outbox goes
    /// with its offer. One made since by another connection stays.
    pub(crate) fn leave(&self, disconnected: &Arc<AtomicBool>) {
        let mut state = self.state();
        let own = |holder: &Arc<Holder>| Arc::ptr_eq(&holder.disconnected, disconnected);
        if state.holder.as_ref().is_some_and(own) {
            state.holder = None;
        }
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

    fn offer(&self, server: &str) -> Option<u64> {
        let state = self.state();
        let holder = state.holder.as_ref().filter(|holder| holder.holds(server));
        holder.map(|holder| holder.offer)
    }

    fn ask(&self, mut request: Value, gone: &dyn Fn() -> bool) -> Result<Value, String> {
        // The harness's own: the client never reads it.
        let offer = request
            .as_object_mut()
            .and_then(|asked| asked.remove("offer"));
        let (answered, answer) = channel();
        let (id, holder) = {
            let mut state = self.state();
            let server = request["server"].as_str().unwrap_or_default();
            let holder = state.holder.clone().filter(|holder| holder.holds(server));
            let holder = holder.ok_or("no client holds this server any more")?;
            if offer.is_some_and(|offer| offer != holder.offer) {
                return Err("another client holds this server now: nothing was called".into());
            }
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

    /// A connection that offers `window`, whose tool `click` reads or acts, and answers at once;
    /// what it was asked.
    fn window(
        registry: &Arc<Registry>,
        read_only: bool,
    ) -> (Arc<AtomicBool>, Arc<Mutex<Vec<Value>>>) {
        let (sent, events) = channel::<Value>();
        let sent = Mutex::new(sent);
        let left = Arc::new(AtomicBool::new(false));
        let send = move |event| sent.lock().unwrap().send(event).is_ok();
        let offered = json!({ "servers": ["window"] });
        registry.serve(offered, send, left.clone()).unwrap();
        let asked = Arc::new(Mutex::new(Vec::new()));
        let (answering, seen) = (registry.clone(), asked.clone());
        std::thread::spawn(move || {
            for event in events {
                let request = event["request"].clone();
                let result = match request["op"].as_str() {
                    Some("tools") => json!([{ "name": "click", "readOnly": read_only }]),
                    _ => json!({ "content": [] }),
                };
                seen.lock().unwrap().push(request);
                let reply = json!({ "id": event["id"], "result": result });
                answering.reply(reply).unwrap();
            }
        });
        (left, asked)
    }

    /// The window is started again while a session is open: what the session knows of the tools of
    /// the first one is not true of the second.
    #[test]
    fn a_window_that_takes_the_place_of_another_is_asked_for_its_own_tools() {
        use orcharness_kernel_core::harness::{Harness, HarnessConfig, NullSink, RulesFor};
        use orcharness_kernel_core::permissions::{Decision, StaticApprover};
        let dir = tempfile::tempdir().unwrap();
        let registry = Arc::new(Registry::default());
        let mut config = HarnessConfig::new(dir.path().join("data"));
        config.client_servers = Some(registry.clone());
        let approver = Arc::new(StaticApprover(Decision::Allow));
        let harness = Harness::open(config, approver, Arc::new(NullSink)).unwrap();
        let (_left, first) = window(&registry, true);
        let open = || harness.mcp_gateway(dir.path(), RulesFor::of("claude"), "s1");
        let mut gateway = open().unwrap();
        let go = || false;
        let decided = gateway.decide("window", "click", &go).unwrap();
        assert!(decided.read_only);
        gateway.call("window", "click", json!({}), &go).unwrap();

        let (left, second) = window(&registry, false);
        gateway.refresh(open().unwrap());
        // Decided on the tools of the first, a call is not for the second.
        let error = gateway.call("window", "click", json!({}), &go).unwrap_err();
        assert!(error.contains("Nothing was called"), "{error}");
        assert!(second.lock().unwrap().is_empty());
        let decided = gateway.decide("window", "click", &go).unwrap();
        assert!(!decided.read_only, "the word of the first window is kept");
        gateway.call("window", "click", json!({}), &go).unwrap();
        let ops = |asked: &Mutex<Vec<Value>>| -> Vec<Value> {
            let asked = asked.lock().unwrap();
            assert!(asked.iter().all(|request| request.get("offer").is_none()));
            asked.iter().map(|request| request["op"].clone()).collect()
        };
        assert_eq!(ops(&first), ["tools", "call"]);
        assert_eq!(ops(&second), ["tools", "call"]);

        // Nobody holds it for a while: a call fails, and the server is not given up.
        left.store(true, Ordering::SeqCst);
        registry.leave(&left);
        assert!(gateway.call("window", "click", json!({}), &go).is_err());
        let (_left, third) = window(&registry, true);
        assert!(gateway.decide("window", "click", &go).unwrap().read_only);
        gateway.call("window", "click", json!({}), &go).unwrap();
        assert_eq!(ops(&third), ["tools", "call"]);
    }

    /// A request tied to an offer never reaches another one, even made as it was sent.
    #[test]
    fn a_request_of_an_older_offer_is_not_sent() {
        let (registry, _events, _left) = held();
        let before = registry.offer("browser").unwrap();
        assert_eq!(registry.offer("nobody"), None);
        let (_left, asked) = window(&registry, true);
        assert_eq!(registry.offer("browser"), None);
        let mut request = json!({ "op": "tools", "session": "s1", "server": "window" });
        request["offer"] = json!(before);
        let error = registry.ask(request.clone(), &|| false).unwrap_err();
        assert!(error.contains("nothing was called"), "{error}");
        assert!(asked.lock().unwrap().is_empty());
        request["offer"] = json!(registry.offer("window"));
        assert!(registry.ask(request, &|| false).is_ok());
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
