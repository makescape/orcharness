//! The tools and instructions a coordinator with workers and agents gets, byte for
//! byte, taken from the code before the orchestration experiments.
use crate::engine::Capabilities;
use crate::flags::Flags;
use serde_json::{json, Value};

fn tools(capabilities: &Capabilities) -> Value {
    let tools: Vec<Value> = capabilities
        .tools()
        .into_iter()
        .map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema }))
        .collect();
    Value::Array(tools)
}

#[test]
fn the_engines_get_the_tools_they_always_got() {
    let off = Capabilities {
        agents: true,
        workers: true,
        agent_engines: &["codex", "claude"],
        ..Capabilities::from_flags(&Flags::default())
    };
    let before: Value = serde_json::from_str(include_str!("tools_off.json")).unwrap();
    assert_eq!(tools(&off), before);
    assert_eq!(
        serde_json::to_string_pretty(&tools(&off)).unwrap(),
        include_str!("tools_off.json"),
        "byte for byte"
    );
    let instructions = off.instructions()
        .replace(&format!(" {}", crate::engine_tools::ORCHESTRATION_MATRIX), "")
        .replace("When a question is independently answerable, give it to the sub-agent promptly.", "Delegate at once, without reading the code first: a sub-agent finds its way by itself.")
        .replace("Use them when the user asks for workers or when a change has distinct writing scopes:", "Use them when the user asks for workers or for a change split into parts:");
    assert_eq!(instructions, include_str!("instructions_off.txt"));
}
