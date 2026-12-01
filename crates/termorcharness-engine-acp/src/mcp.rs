//! Termorcharness's MCP server, as far as it answers without the engine: everything but `tools/call`.
use crate::MCP_SERVER;
use serde_json::{json, Value};
use termorcharness_core::engine::{tool_input_schema, Capabilities};

/// Name of the tool that runs a cell, for every provider.
pub const TOOL_NAME: &str = "run_code";

/// The protocol version answered to a client that asks for none.
const MCP_VERSION: &str = "2025-06-18";

/// The JSON-RPC answer to `message`; `None` for a notification, which gets none.
pub(crate) fn reply(message: &Value, capabilities: Capabilities) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(MCP_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": MCP_SERVER, "version": env!("CARGO_PKG_VERSION") },
        }),
        "tools/list" => json!({ "tools": tools(capabilities) }),
        "ping" => json!({}),
        _ => {
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": format!("{method} not supported by this server"),
            } }))
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tools(capabilities: Capabilities) -> Vec<Value> {
    let mut tools = vec![json!({
        "name": TOOL_NAME,
        "description": capabilities.tool_description(),
        "inputSchema": tool_input_schema(),
    })];
    // `delegate`, then the worker tools, as the task has them.
    for tool in capabilities.tools() {
        tools.push(json!({
            "name": tool.name,
            "description": tool.description,
            "inputSchema": tool.input_schema,
        }));
    }
    tools
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mail_is_listed_only_when_offered() {
        for mail in [false, true] {
            let caps = Capabilities {
                workers: true,
                mail,
                ..Default::default()
            };
            let list = tools(caps);
            assert_eq!(list.iter().any(|t| t["name"] == "send_task"), mail);
            assert_eq!(caps.offers("send_task"), mail);
            assert_eq!(list.iter().any(|t| t["name"] == "answer"), mail);
            let worker = Capabilities {
                workers: false,
                ask: true,
                ..caps
            };
            assert_eq!(
                tools(worker).iter().any(|t| t["name"] == "ask_coordinator"),
                mail
            );
            assert!(!worker.offers("answer"));
        }
    }

    #[test]
    fn the_server_lists_run_code_and_delegate_only_when_the_task_delegates() {
        let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let names = |capabilities| {
            reply(&list, capabilities).unwrap()["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["name"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(Capabilities::default()), ["run_code"]);
        let delegates = Capabilities {
            agents: true,
            agent_engines: &["codex"],
            ..Capabilities::default()
        };
        assert_eq!(names(delegates), ["run_code", "delegate"]);
    }

    #[test]
    fn notifications_get_no_answer_and_unknown_methods_an_error() {
        let init = reply(
            &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }),
            Capabilities::default(),
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "kernel");
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(reply(&note, Capabilities::default()).is_none());
        let other = json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" });
        assert_eq!(
            reply(&other, Capabilities::default()).unwrap()["error"]["code"],
            -32601
        );
    }
}
