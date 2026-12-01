use crate::engine::Capabilities;
use crate::flags::Flags;
use serde_json::{json, Value};

#[test]
fn an_automatic_combination_refuses_a_dependency_without_accepted_evidence() {
    use crate::harness::{Harness, HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::Arc;
    use termorcharness_store::journal::Event;

    let dir = tempfile::tempdir().unwrap();
    let harness = Harness::open(
        HarnessConfig::new(dir.path().join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let declaration = Event {
        seq: 1,
        ts_ms: 1,
        task_id: "coordinator".into(),
        turn: Some(1),
        kind: "plan.declared".into(),
        payload: json!({"plan":"p1","automatic":{},"nodes":[
            {"id":"a","title":"a","prompt":"do a"},
            {"id":"b","title":"b","prompt":"join","after":["a"],"combine":true}
        ]}),
    };
    let mut plans = super::super::replay::replay_with_evidence(&[declaration]);
    let plan = plans.pop().unwrap();
    let combine = harness.combine_of(&plan, 1).unwrap();
    assert!(combine
        .parts
        .unwrap_err()
        .contains("no accepted checkpoint"));
}

fn tools(capabilities: Capabilities) -> Value {
    let tools: Vec<Value> = capabilities
        .tools()
        .into_iter()
        .map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": t.input_schema }))
        .collect();
    Value::Array(tools)
}

fn all(flags: &Flags) -> Capabilities {
    Capabilities {
        agents: true,
        workers: true,
        agent_engines: &["codex", "claude"],
        ..Capabilities::from_flags(flags)
    }
}

/// What the engines got before `plan.combine` existed, taken from the code then.
#[test]
fn flag_off_the_engines_get_the_tools_they_always_got() {
    let off = all(&Flags::default());
    assert!(!off.combine, "off by default");
    let before: Value = serde_json::from_str(include_str!("tools_off.json")).unwrap();
    assert_eq!(tools(off), before);
    assert_eq!(
        serde_json::to_string_pretty(&tools(off)).unwrap(),
        include_str!("tools_off.json"),
        "byte for byte"
    );
    let instructions = off.instructions()
        .replace(&format!(" {}", crate::engine_tools::ORCHESTRATION_MATRIX), "")
        .replace("When a question is independently answerable, give it to the sub-agent promptly.", "Delegate at once, without reading the code first: a sub-agent finds its way by itself.")
        .replace("Use them when the user asks for workers or when a change has distinct writing scopes:", "Use them when the user asks for workers or for a change split into parts:");
    assert_eq!(instructions, include_str!("instructions_off.txt"));
}

#[test]
fn flag_on_a_node_may_combine_and_the_rest_is_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let flags = Flags::load(dir.path(), None, &["plan.combine".to_owned()]).unwrap();
    let on = all(&flags);
    assert!(on.combine);
    let (on, off) = (tools(on), tools(all(&Flags::default())));
    let plan = |tools: &Value| {
        tools
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == "plan_tasks")
            .unwrap()
            .clone()
    };
    let item = &plan(&on)["inputSchema"]["properties"]["tasks"]["items"];
    assert_eq!(item["properties"]["combine"]["type"], "boolean");
    assert_eq!(
        item["required"],
        json!(["id", "title", "prompt"]),
        "never required"
    );
    let described = plan(&on)["description"].as_str().unwrap().to_owned();
    assert!(described.contains("may set `combine`"), "{described}");
    assert!(described.starts_with(plan(&off)["description"].as_str().unwrap()));
    assert_eq!(
        crate::engine::termorcharness_beside_sandbox(&described),
        Vec::<String>::new()
    );
    // Every other tool as it was.
    let others = |tools: &Value| -> Vec<Value> {
        tools
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"] != "plan_tasks")
            .cloned()
            .collect()
    };
    assert_eq!(others(&on), others(&off));
}
