//! Orcharness's MCP server, as far as it answers without the engine: everything but `tools/call`.
use crate::MCP_SERVER;
use orcharness_kernel_core::engine::{tool_input_schema, Capabilities};
use serde_json::{json, Value};

/// Name of the tool that runs a cell, for every provider.
pub const TOOL_NAME: &str = "run_code";
/// OpenCode's managed `read` plugin calls this through its kernel MCP connection.
pub(crate) const READ_TEXT: &str = "read_text";

/// The protocol version answered to a client that asks for none.
const MCP_VERSION: &str = "2025-06-18";

/// The JSON-RPC answer to `message`; `None` for a notification, which gets none.
pub(crate) fn reply(
    message: &Value,
    capabilities: &Capabilities,
    read_text: bool,
) -> Option<Value> {
    let id = message.get("id")?.clone();
    let method = message["method"].as_str().unwrap_or_default();
    let result = match method {
        "initialize" => json!({
            "protocolVersion": message["params"]["protocolVersion"].as_str().unwrap_or(MCP_VERSION),
            "capabilities": { "tools": {} },
            "serverInfo": { "name": MCP_SERVER, "version": env!("CARGO_PKG_VERSION") },
        }),
        "tools/list" => json!({ "tools": tools(capabilities, read_text) }),
        "ping" => json!({}),
        _ => {
            return Some(json!({ "jsonrpc": "2.0", "id": id, "error": {
                "code": -32601, "message": format!("{method} not supported by this server"),
            } }))
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

fn tools(capabilities: &Capabilities, read_text: bool) -> Vec<Value> {
    let mut tools = vec![json!({
        "name": TOOL_NAME,
        "description": capabilities.tool_description(),
        "inputSchema": tool_input_schema(),
    })];
    if read_text {
        tools.push(json!({
            "name": READ_TEXT,
            "description": "Read a regular text file within the task through the Orcharness kernel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "offset": { "type": "integer", "minimum": 1 },
                    "limit": { "type": "integer", "minimum": 1 },
                    "_orcharnessCallId": { "type": "string", "maxLength": 512 },
                },
                "required": ["path"],
            },
        }));
    }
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
    fn a_coordinator_lists_the_four_worker_tools_only() {
        let caps = Capabilities {
            workers: true,
            ..Default::default()
        };
        let names: Vec<_> = tools(&caps, false)
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            names,
            ["run_code", "spawn_task", "plan_tasks", "wait", "result"]
        );
        for removed in ["send_task", "answer", "ask_coordinator"] {
            assert!(!caps.offers(removed), "{removed}");
        }
    }

    #[test]
    fn the_server_lists_run_code_and_delegate_only_when_the_task_delegates() {
        let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let names = |capabilities: Capabilities| {
            reply(&list, &capabilities, false).unwrap()["result"]["tools"]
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

    /// A server with `codemode: false`: the bridge server lists its tools after
    /// orcharness's, and the engine serves their calls.
    #[test]
    fn the_bridge_lists_and_serves_a_native_mcp_tool() {
        let native = Capabilities {
            mcp: true,
            mcp_tools: vec![orcharness_kernel_core::engine::ToolSpec {
                name: "gh_get-issue".into(),
                description: "Get one issue".into(),
                input_schema: json!({ "type": "object" }),
            }]
            .into(),
            ..Capabilities::default()
        };
        let list = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" });
        let tools = reply(&list, &native, false).unwrap()["result"]["tools"].clone();
        assert_eq!(tools[0]["name"], "run_code");
        assert_eq!(
            tools[1],
            json!({ "name": "gh_get-issue", "description": "Get one issue",
                    "inputSchema": { "type": "object" } })
        );
        assert!(native.offers("gh_get-issue"));
    }

    #[test]
    fn notifications_get_no_answer_and_unknown_methods_an_error() {
        let init = reply(
            &json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": { "protocolVersion": "2025-11-25" } }),
            &Capabilities::default(),
            false,
        )
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-11-25");
        assert_eq!(init["result"]["serverInfo"]["name"], "kernel");
        let note = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
        assert!(reply(&note, &Capabilities::default(), false).is_none());
        let other = json!({ "jsonrpc": "2.0", "id": 2, "method": "resources/list" });
        assert_eq!(
            reply(&other, &Capabilities::default(), false).unwrap()["error"]["code"],
            -32601
        );
    }
}
