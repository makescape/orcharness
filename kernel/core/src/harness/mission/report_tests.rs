use super::*;
use crate::engine::ToolResult;

fn assigned(directory: &std::path::Path) -> (Harness, Arc<Scripted>, Task) {
    let executor = Arc::new(Scripted {
        repo: repository(directory, false),
        omit_report: true,
        ..Default::default()
    });
    let harness = open(&directory.join("data"), &executor);
    seed(&harness, &executor);
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    let id = view["execution"]["trials"][0]["attempt"]["taskId"]
        .as_str()
        .unwrap();
    let worker = start_scripted_task(&harness, &executor, id);
    (harness, executor, worker)
}

fn success() -> Value {
    json!({"outcome":"succeeded","summary":"Updated the first file","changed_files":["a.txt"],"problems":[]})
}

#[test]
fn a_report_declaration_requires_no_card_but_respects_the_operator_policy() {
    use crate::permissions::{PermissionRequest, Policy, RequestKind, Rule};
    let request = PermissionRequest {
        kind: RequestKind::Tool,
        name: "report".into(),
        input: success(),
    };
    let mut policy = Policy::default();
    assert_eq!(policy.evaluate(&request).rule, Rule::Allow);
    for rule in [Rule::Deny, Rule::Ask] {
        policy.rules.insert("tool:report".into(), rule);
        assert_eq!(
            PermissionMode::Auto
                .apply(&request, policy.evaluate(&request))
                .rule,
            rule
        );
    }
}

fn submit(harness: &Harness, task: &mut Task, input: Value) -> ToolResult {
    let engine = ScriptedEngine::new(vec![]);
    harness
        .turn_tool(
            task,
            "worker-call".into(),
            "report".into(),
            input,
            None,
            Some(&engine),
        )
        .unwrap()
        .0
}

#[test]
fn a_real_report_tool_call_survives_restart_before_any_executor_poll() {
    let dir = tempfile::tempdir().unwrap();
    let (harness, executor, mut worker) = assigned(dir.path());
    let mut engine = ScriptedEngine::new(vec![
        EngineStep::UseTool {
            id: "result".into(),
            name: "report".into(),
            input: success(),
        },
        EngineStep::Say {
            text: "Done".into(),
        },
    ]);
    harness
        .run_turn(&mut worker, "Complete the assigned task", &mut engine)
        .unwrap();
    let events = harness
        .journal
        .task_kinds(&[&worker.id], &["mission.worker_report"])
        .unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].payload["report"]["attemptId"], worker.id);
    assert_eq!(events[0].payload["report"]["workerProvider"], "scripted");
    assert_eq!(events[0].turn, Some(1));
    drop(worker);
    drop(harness);
    let harness = open(&dir.path().join("data"), &executor);
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    assert_eq!(executor.calls("launch"), ["a", "b"]);
    assert!(executor.calls("reminder").is_empty());
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
}

#[test]
fn only_the_assigned_worker_can_send_one_valid_report_per_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (harness, executor, mut worker) = assigned(dir.path());
    let mut manual = start_scripted_task(&harness, &executor, "manual");
    assert!(harness.mission_report_tool(&manual.id).unwrap().is_none());
    let tool = harness.mission_report_tool(&worker.id).unwrap().unwrap();
    assert_eq!(tool.name, "report");
    assert_eq!(
        tool.input_schema["properties"]["summary"]["maxLength"],
        1200
    );
    assert!(matches!(
        submit(&harness, &mut manual, success()),
        ToolResult::Denied { .. }
    ));
    for (field, invalid) in [
        ("attemptId", json!("different")),
        ("worker_provider", json!("other-provider")),
        ("summary", json!("x".repeat(1201))),
        ("changed_files", json!(["../outside"])),
        ("outcome", json!("blocked")),
        ("question", json!("not blocked")),
    ] {
        let mut input = success();
        input[field] = invalid;
        assert!(
            matches!(
                submit(&harness, &mut worker, input),
                ToolResult::Denied { .. }
            ),
            "{field}"
        );
    }
    assert!(matches!(
        submit(&harness, &mut worker, success()),
        ToolResult::Completed { .. }
    ));
    assert!(matches!(
        submit(&harness, &mut worker, success()),
        ToolResult::Denied { .. }
    ));
    assert_eq!(
        harness
            .journal
            .task_kinds(&[&worker.id], &["mission.worker_report"])
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn a_consumed_blocked_report_cannot_answer_itself_or_be_replayed_on_the_next_turn() {
    let dir = tempfile::tempdir().unwrap();
    let (harness, executor, mut worker) = assigned(dir.path());
    let mut input = success();
    input["outcome"] = json!("blocked");
    input["question"] = json!("Which label?");
    assert!(matches!(
        submit(&harness, &mut worker, input),
        ToolResult::Completed { .. }
    ));
    harness.sweep_missions().unwrap();
    let view = harness.mission_state("mission-test").unwrap();
    let id = &view["execution"]["trials"][0]["phase"]["question"]["id"];
    assert!(id.is_string());
    harness.decide_mission("mission-test",serde_json::from_value(json!({
        "revision":"fixture-revision","action":"answer","operator":"fixture","idempotencyKey":"answer-1",
        "questionId":id,"answer":"Use a neutral label"
    })).unwrap()).unwrap();
    harness.sweep_missions().unwrap();
    worker.turn += 1;
    assert!(matches!(
        submit(&harness, &mut worker, success()),
        ToolResult::Completed { .. }
    ));
    for _ in 0..5 {
        harness.sweep_ready_missions().unwrap();
    }
    assert_eq!(executor.calls("answer"), ["a"]);
    assert_eq!(
        harness.mission_state("mission-test").unwrap()["state"],
        "verified"
    );
}
