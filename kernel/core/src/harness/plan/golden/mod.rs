//! The tools and instructions a coordinator with workers and agents gets, byte for
//! byte, taken from the code before the orchestration experiments.
use crate::engine::Capabilities;
use crate::flags::Flags;
use serde_json::{json, Value};

fn tools(capabilities: &Capabilities) -> Value {
    let tools: Vec<Value> = capabilities
        .tools()
        .into_iter()
        .map(|t| json!({ "name": t.name, "description": historical(&t.description), "inputSchema": serde_json::from_str::<Value>(&historical(&t.input_schema.to_string())).unwrap() }))
        .collect();
    Value::Array(tools)
}

/// Maps today's wording back to the frozen snapshots. Each change of a text the engines read
/// is intentional (orchestration matrix, delegation, the digit rule: DEV-TOAUTH-44, 46, 47).
pub(crate) fn historical(text: &str) -> String {
    text.replace(crate::engine::LOOK_IT_UP, "")
        .replace("needed for the protected paths the project had (", "needed for protected paths (")
        .replace(crate::engine::SHOW_IMAGES, "")
        .replace(" Asking the operator through a route the task context offers for it (such as `orcharness.host_command`) is not working around a refusal.", "")
        .replace("When a question is independently answerable, give it to the sub-agent promptly.", "Delegate at once, without reading the code first: a sub-agent finds its way by itself.")
        .replace("Use them when the user asks for workers or when a change has distinct writing scopes:", "Use them when the user asks for workers or for a change split into parts:")
        .replace("Use it when the user asks for sub-agents or for another", "Use it when the user asks for sub-agents, for an audit, or for another")
        .replace("and for independent read-only work that gains from a fresh context or a parallel run.", "and for independent read-only work worth doing in parallel.")
        .replace("keep each `prompt` short: the scope, the question and what it needs from this conversation, not a method", "keep each `prompt` under 60 words: the scope and the question, not a method")
        .replace("The whole task, kept short: its scope, its question and what it needs from this conversation.", "The whole task, in under 60 words: its scope and its question.")
        .replace(
            " When code you write must read, compare or print integers of any size from text (prices, versions, counts), its module calls `sys.set_int_max_str_digits(0)` when it is imported and you test each of those functions with a 5000-digit number: by default Python raises `ValueError` converting an integer of more than 4300 digits between text and `int` (`int(text)`, `str(n)`, f-strings).",
            " Python refuses to convert an integer of more than 4300 digits between text and `int` (`int(text)`, `str(n)`, f-strings): every module of code you write that must take numbers of any size calls `sys.set_int_max_str_digits(0)` when it is imported, and you test each function that reads, compares or prints numbers from text with a 5000-digit number.",
        )
}

#[test]
fn live_engine_guidance_keeps_the_revised_matrix_delegate_and_digit_rule() {
    let capabilities = Capabilities {
        agents: true,
        workers: true,
        agent_engines: &["codex", "claude"],
        ..Capabilities::from_flags(&Flags::default())
    };
    let instructions = capabilities.instructions();
    for old in [
        "State the observable signal",
        "for an audit",
        "under 60 words",
    ] {
        assert!(!instructions.contains(old), "{old}");
    }
    assert!(instructions.contains("Choose the smallest justified orchestration"));
    let digits = instructions
        .split_once(
            "When code you write must read, compare or print integers of any size from text",
        )
        .unwrap()
        .1;
    assert!(digits.contains("by default Python raises `ValueError`"));
    assert!(digits.contains("a 5000-digit number"));
    let delegate = capabilities
        .tools()
        .into_iter()
        .find(|tool| tool.name == "delegate")
        .unwrap();
    let schema = delegate.input_schema.to_string();
    assert!(schema.contains("The whole task, kept short"));
    assert!(!schema.contains("under 60 words"));
}

#[test]
fn the_engines_get_the_tools_they_always_got() {
    let off = Capabilities {
        // orcharness.grep is on by default since 09/12/2026; the snapshot predates it.
        grep: false,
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
    assert_eq!(
        historical(&off.instructions()),
        include_str!("instructions_off.txt")
    );
}
