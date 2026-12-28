//! The provider boundary is observed at dispatch. No provider, sign-in or
//! model request is needed to exercise persistence and recovery here.
use super::*;
use crate::engine::{Engine, EngineError, EngineStep, ToolResult};
use crate::harness::resume::tests::event;
use crate::harness::{HarnessConfig, Identity, NullSink};
use crate::permissions::{Decision, StaticApprover};
use serde_json::json;
use std::sync::Arc;

fn guard(created: &Event) -> FreshContext<'static> {
    FreshContext {
        turn: 1,
        created: (created.seq, created.ts_ms),
        account: "default",
        instance: "claude",
    }
}

#[test]
fn fresh_context_checks_the_visible_turn_the_owner_and_idle_state() {
    let mut events = vec![
        event(
            1,
            None,
            "task.created",
            json!({"instance":"claude","account":"default","permissionMode":"auto"}),
        ),
        event(
            2,
            None,
            "engine.claude.isolation",
            json!({"isolation":"kernel"}),
        ),
        event(3, Some(1), "turn.started", json!({"consigne":"OLD"})),
        event(4, Some(1), "turn.finished", json!({})),
    ];
    let mut target = guard(&events[0]);
    target.check(&events).unwrap();
    target.turn = 0;
    assert!(target.check(&events).is_err());
    target.turn = 2;
    assert!(target.check(&events).is_err());
    target.turn = 1;
    target.created.0 += 1;
    assert!(target.check(&events).is_err());
    target.created.0 -= 1;
    target.created.1 += 1;
    assert!(target.check(&events).is_err());
    target.created.1 -= 1;
    target.account = "work";
    assert!(target.check(&events).is_err());
    target.account = "default";
    target.instance = "other";
    assert!(target.check(&events).is_err());
    target.instance = "claude";
    for (kind, payload) in [
        ("turn.started", json!({"consigne":"running"})),
        ("turn.queued_by_user", json!({"admissionId":"waiting"})),
        ("task.mode_changed", json!({"to":"plan"})),
        (
            "goal.created",
            json!({"id":"g1","spec":{"objective":"old"}}),
        ),
        ("task.engine_changed", json!({"to":"codex"})),
        ("engine.claude.isolation", json!({"isolation":"native"})),
        ("task.workers", json!({"enabled":true})),
        ("mission.started", json!({})),
        ("kernel.job_started", json!({"id":"1-1"})),
        ("kernel.job_finished", json!({"id":"1-1"})),
        ("user.shell_requested", json!({"command":"not executed"})),
        (
            "checkpoint.restored",
            json!({"turnEdit":{"turn":1,"reverted":true}}),
        ),
    ] {
        events.push(event(5, Some(2), kind, payload));
        assert!(target.check(&events).is_err(), "{kind}");
        events.pop();
    }
    for field in ["worker", "system", "worktreeReader"] {
        events[0].payload[field] = json!({});
        assert!(target.check(&events).is_err(), "{field}");
        events[0].payload.as_object_mut().unwrap().remove(field);
    }
    events.push(event(5, None, "goal.created", json!({"id":"g1"})));
    events.push(event(
        6,
        None,
        "goal.status",
        json!({"id":"g1","status":"paused"}),
    ));
    assert!(target.check(&events).is_err());
    events.truncate(4);
    events.push(event(5, Some(2), "turn.started", json!({})));
    events.push(event(6, Some(2), "turn.finished", json!({})));
    assert!(target.check(&events).is_err());
    events.push(event(
        7,
        None,
        "checkpoint.restored",
        json!({"turnEdit":{"turn":2,"reverted":true}}),
    ));
    target.check(&events).unwrap();
    events.push(event(
        8,
        None,
        "turn.queued_by_user",
        json!({"freshContext":true}),
    ));
    assert!(fork(&events, &events[..4]).is_empty());
}

#[derive(Default)]
struct Inputs(Vec<String>);

impl Engine for Inputs {
    fn supports_runtime(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        "prompt-recorder"
    }
    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.0.push(prompt.to_owned());
        Ok(())
    }
    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(EngineStep::Done)
    }
}

#[test]
fn fresh_context_only_sends_the_new_message_warm_and_after_a_lost_reply() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    let mut cases = vec![(false, false), (true, false)];
    if cfg!(feature = "orchestration") {
        cases.extend([(true, true), (false, true)]);
    }
    for (reopen, context) in cases {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let file = project.join("keep.txt");
        std::fs::write(&file, "unchanged").unwrap();
        let open = || {
            Harness::open(
                HarnessConfig::new(&data),
                Arc::new(StaticApprover(Decision::Deny {
                    reason: "no tools".into(),
                })),
                Arc::new(NullSink),
            )
            .unwrap()
        };
        let mut harness = open();
        let id = "desk-fresh";
        let mut task = harness
            .create_task_in_folder_as(
                &project,
                id,
                PermissionMode::Auto,
                Identity {
                    account: Some("default".into()),
                    instance: Some("claude".into()),
                    engine: None,
                },
            )
            .unwrap();
        harness
            .run_turn(&mut task, "OLD-REQUEST", &mut Inputs::default())
            .unwrap();
        let journal = harness.journal();
        let created = journal
            .latest_task_kind(id, "task.created")
            .unwrap()
            .unwrap();
        journal
            .append(
                id,
                None,
                "engine.claude.isolation",
                json!({"isolation":"kernel"}),
            )
            .unwrap();
        journal
            .append(
                id,
                None,
                "engine.claude.session",
                json!({"sessionId":"old","notes":"OLD-NOTES"}),
            )
            .unwrap();
        journal
            .append(
                id,
                None,
                "user.shell_result",
                json!({"result":{"output":"OLD-SHELL"}}),
            )
            .unwrap();
        let ask = |guard| {
            harness.queue_fresh_turn(
                id,
                &"1".repeat(64),
                &"2".repeat(64),
                json!({"admissionId":"abc","consigne":"FRESH","attended":true}),
                guard,
            )
        };
        let busy = crate::harness::turn::running::none_runs(&task.scratch)
            .unwrap()
            .unwrap();
        assert!(ask(guard(&created)).is_err());
        drop(busy);
        let mut stale = guard(&created);
        stale.created.1 += 1;
        assert!(ask(stale).is_err());
        assert!(journal.fresh_admission(id).unwrap().is_none());
        assert!(crate::harness::recap(&journal.task_events(id).unwrap()).contains("OLD-REQUEST"));
        let (accepted, unique) = ask(guard(&created)).unwrap();
        assert!(unique && accepted.payload["freshContext"] == true);
        let held = crate::harness::turn::running::none_runs(&task.scratch)
            .unwrap()
            .unwrap();
        assert!(harness
            .fail_queued_turn(id, "abc", "duplicate host")
            .is_err());
        drop(held);
        assert!(journal
            .latest_task_kind(id, "turn.admission_failed")
            .unwrap()
            .is_none());
        assert!(harness.check_conversation(&task).is_err());
        let mut engine = Inputs::default();
        assert!(harness.run_turn(&mut task, "stale", &mut engine).is_err());
        assert!(engine.0.is_empty());
        if reopen {
            harness.close_task(task).unwrap();
            drop(harness);
            harness = open();
            let opened = harness.reopen_task(id).unwrap();
            assert!(opened.recap.is_empty(), "{}", opened.recap);
            task = opened.task;
        } else {
            task.add_note("OLD-NOTE".into());
            task.begin_fresh_context("abc".into());
        }
        if context {
            harness
                .configure_runtime(
                    &mut task,
                    crate::harness::RuntimeOptions {
                        context: true,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        harness
            .run_admitted_turn(&mut task, "FRESH", &mut engine, Some("abc"))
            .unwrap();
        assert_eq!(engine.0, ["FRESH"]);
        assert!(harness
            .run_admitted_turn(&mut task, "FRESH", &mut engine, Some("abc"))
            .is_err());
        assert_eq!(engine.0.len(), 1);
        let events = harness.journal().task_events(id).unwrap();
        let started = events.iter().rfind(|e| e.kind == "turn.started").unwrap();
        assert_eq!(started.payload["freshContext"], true);
        assert_eq!(started.payload["admissionId"], "abc");
        assert!(events
            .iter()
            .any(|e| e.payload["consigne"] == "OLD-REQUEST"));
        assert!(crate::harness::native_session(&events, "claude").is_none());
        harness.close_task(task).unwrap();
        let opened = harness.reopen_task(id).unwrap();
        assert!(opened.recap.contains("FRESH") && !opened.recap.contains("OLD-"));
        harness.close_task(opened.task).unwrap();
        assert_eq!(std::fs::read_to_string(file).unwrap(), "unchanged");
    }
}
