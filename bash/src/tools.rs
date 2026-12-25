//! Our tools as an MCP server gives them, for the engines that take them so: Claude Code
//! (`claude`), OpenCode (`opencode`) and the ACP agents (`acp`).

use crate::agent::{self, Config, Harness};
use serde_json::{Value, json};

const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// The definitions `tools/list` serves.
pub fn definitions(cfg: &Config) -> Value {
    let mut tools = vec![json!({
        "name": "bash",
        "description": agent::tool_description(cfg),
        "inputSchema": agent::input_schema(cfg),
    })];
    if cfg.view_media {
        tools.push(json!({
            "name": "view_media",
            "description": crate::media::description(),
            "inputSchema": crate::media::input_schema(),
        }));
    }
    if let Some((name, description, schema)) = agent::delegate::definition(cfg) {
        tools.push(json!({"name": name, "description": description, "inputSchema": schema}));
    }
    json!(tools)
}

/// Answers one MCP request (`bash` and `delegate`: these engines take no image of ours);
/// `Some(stop)` ends the run after the answer.
pub fn answer(h: &mut Harness, request: &Value) -> Result<(Value, Option<&'static str>), String> {
    let id = request["id"].clone();
    let result = |result: Value| json!({"jsonrpc": "2.0", "id": id, "result": result});
    let answer = match request["method"].as_str().unwrap_or_default() {
        "initialize" => {
            let asked = request["params"]["protocolVersion"]
                .as_str()
                .unwrap_or_default();
            let version = PROTOCOLS
                .into_iter()
                .find(|v| *v == asked)
                .unwrap_or(PROTOCOLS[0]);
            result(
                json!({"protocolVersion": version, "capabilities": {"tools": {}},
                "serverInfo": {"name": "orcharness-bash", "version": env!("CARGO_PKG_VERSION")}}),
            )
        }
        "ping" => result(json!({})),
        "tools/list" => result(json!({"tools": definitions(h.cfg)})),
        "tools/call" => {
            let params = &request["params"];
            let content = |text: &str, error: bool| json!({"content": [{"type": "text", "text": text}], "isError": error});
            if params["name"] == "delegate" && !h.cfg.delegates.is_empty() {
                let (text, error) = h.delegate(&params["arguments"])?;
                return Ok((result(content(&text, error)), None));
            }
            let refuse =
                (params["name"] != "bash").then_some("unknown tool: only bash is available");
            match h.bash(&params["arguments"], refuse)? {
                Some((mut text, error)) => {
                    h.append_meter(&mut text)?;
                    result(content(&text, error))
                }
                None => {
                    let text = "error: the tool call limit is reached";
                    return Ok((result(content(text, true)), Some("max_tool_calls")));
                }
            }
        }
        method => json!({"jsonrpc": "2.0", "id": id,
            "error": {"code": -32601, "message": format!("Method not found: {method}")}}),
    };
    Ok((answer, None))
}
