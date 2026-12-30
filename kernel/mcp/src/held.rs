//! Servers a client of the harness holds itself (Inser's browser): no process, no URL. The
//! hub asks that client, over the connection it already has, and gets the answer there. The
//! requests are those orcharness-bash sends for its own sessions: `tools` and `call`.
use crate::{Failure, Transport, Wait, LEGACY_VERSION};
use serde_json::{json, Value};
use std::sync::Arc;

/// The clients that hold servers, given by the host.
pub trait ClientServers: Send + Sync + std::fmt::Debug {
    /// The names of the servers a client holds now, sorted.
    fn names(&self) -> Vec<String>;

    /// Which offer `server` comes from now: another number once another client took its place, or
    /// the same one offered it again, since its tools may be others. `None`: nobody holds it, or
    /// it is always the same.
    fn offer(&self, _server: &str) -> Option<u64> {
        None
    }

    /// Sends `request` (`op`, `session`, `server`…) to the client that holds `server` and
    /// waits for its answer. Once `gone` says so the wait ends and the client is told. With an
    /// `offer` in it, no client but that one gets it.
    fn ask(&self, request: Value, gone: &dyn Fn() -> bool) -> Result<Value, String>;
}

/// One server of a client, for one session. Whatever the client answers, a call is sent once.
pub(crate) struct Held {
    pub(crate) clients: Arc<dyn ClientServers>,
    pub(crate) server: String,
    pub(crate) session: String,
    /// The offer this connection was opened on: its tools are those of that one.
    pub(crate) offer: Option<u64>,
}

impl Held {
    fn ask(&self, mut request: Value, wait: Wait) -> Result<Value, Failure> {
        request["server"] = json!(self.server);
        request["session"] = json!(self.session);
        if let Some(offer) = self.offer {
            request["offer"] = json!(offer);
        }
        let asked = self.clients.ask(request, &|| wait.left().is_err());
        // The stop or the deadline ends the wait: say which, not what the client said of it.
        asked.map_err(|message| match wait.left() {
            Err(over) => over,
            Ok(_) => Failure::Rpc {
                method: "client".into(),
                message,
            },
        })
    }

    fn tools(&self, wait: Wait) -> Result<Value, Failure> {
        let listed = self.ask(json!({ "op": "tools" }), wait)?;
        let tools: Vec<Value> = listed
            .as_array()
            .into_iter()
            .flatten()
            .map(|tool| {
                json!({
                    "name": tool["name"],
                    "description": tool["description"],
                    "inputSchema": tool["inputSchema"],
                    "annotations": { "readOnlyHint": tool["readOnly"] == true },
                })
            })
            .collect();
        Ok(json!({ "tools": tools }))
    }
}

impl Transport for Held {
    /// Gone and not replaced, it stays: its client may come back, and nothing is sent meanwhile.
    fn replaced(&self) -> bool {
        let now = self.clients.offer(&self.server);
        now.is_some() && now != self.offer
    }

    fn send(
        &mut self,
        message: &Value,
        id: Option<u64>,
        wait: Wait,
        _headers: &[(String, String)],
    ) -> Result<Option<Value>, Failure> {
        let Some(id) = id else { return Ok(None) };
        let params = &message["params"];
        let result = match message["method"].as_str().unwrap_or_default() {
            "initialize" => json!({
                "protocolVersion": LEGACY_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": self.server, "version": "1" },
            }),
            "tools/list" => self.tools(wait)?,
            "tools/call" => {
                let call = json!({
                    "op": "call", "tool": params["name"], "arguments": params["arguments"],
                });
                self.ask(call, wait)?
            }
            method => {
                return Err(Failure::Rpc {
                    method: method.to_owned(),
                    message: "not offered by a server its client holds".into(),
                })
            }
        };
        Ok(Some(
            json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        ))
    }
}
