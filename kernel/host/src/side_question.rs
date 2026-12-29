//! Side questions run alongside the task, with no command sent to its session.

use crate::{engines, HarnessHost};
use engines::{AccountId, EngineChoice};
use orcharness_kernel_core::engine::{Engine, ModelChoice};
use orcharness_kernel_core::harness::{side_question_identity, AgentDeadline};
use std::path::Path;

impl HarnessHost {
    /// Answer against a read-only snapshot without admitting a turn or changing the task.
    pub fn side_question(&self, task_id: &str, question: &str) -> Result<String, String> {
        let ready = self.ready_ref()?;
        self.side_question_with(
            task_id,
            question,
            |choice, account, instance, worktree, model, deadline| {
                if !matches!(choice.id(), "codex" | "claude") {
                    return Err(format!(
                        "{} does not support isolated side questions",
                        choice.name()
                    ));
                }
                // Read the same bound instance as the main task without touching the
                // task's secret registry or opening a new task/session in the host.
                let account = AccountId::parse(account).map_err(|error| error.to_string())?;
                let instance = instance
                    .map(crate::providers::InstanceId::parse)
                    .transpose()?;
                let bound = self.bind_instance_read_only(choice, instance.as_ref(), &account)?;
                let (identity, _) = bound.identity(&ready.data_dir)?;
                engines::connect_without_tools(
                    choice,
                    &identity,
                    &ready.data_dir,
                    worktree,
                    orcharness_kernel_core::engine::SIDE_QUESTION_INSTRUCTIONS,
                    model,
                    deadline,
                )
            },
        )
    }

    fn side_question_with(
        &self,
        task_id: &str,
        question: &str,
        connect: impl FnOnce(
            EngineChoice,
            &str,
            Option<&str>,
            &Path,
            &ModelChoice,
            &AgentDeadline,
        ) -> Result<Box<dyn Engine>, String>,
    ) -> Result<String, String> {
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let events = ready
            .harness
            .journal()
            .task_events(task_id)
            .map_err(|e| e.to_string())?;
        let created = events
            .iter()
            .find(|event| event.kind == "task.created")
            .ok_or("the task has no context yet")?;
        let (engine, account, instance) =
            side_question_identity(&events).ok_or("the task has no engine for a side question")?;
        let choice = EngineChoice::parse_on(engine, &ready.data_dir)?;
        let worktree = created.payload["worktree"]
            .as_str()
            .map(Path::new)
            .ok_or("the task has no workspace")?;
        let model = crate::engine_restart::journaled_model(&events, engine)?.unwrap_or_default();
        ready
            .harness
            .side_question(task_id, engine, &events, question, |deadline| {
                connect(choice, account, instance, worktree, &model, deadline)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_core::engine::{EngineError, EngineStep, ScriptedEngine, ToolResult};
    use serde_json::json;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::Duration;

    struct Running {
        ready: Sender<()>,
        finish: Receiver<()>,
    }

    impl Engine for Running {
        fn name(&self) -> &str {
            "codex"
        }

        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }

        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.ready.send(()).unwrap();
            self.finish
                .recv_timeout(Duration::from_secs(5))
                .map_err(|error| EngineError(error.to_string()))?;
            Ok(EngineStep::Done)
        }
    }

    struct Answer {
        captured: Sender<String>,
        step: Option<EngineStep>,
    }

    impl Engine for Answer {
        fn name(&self) -> &str {
            "codex"
        }

        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            self.captured.send(prompt.to_owned()).unwrap();
            Ok(())
        }

        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(self.step.take().unwrap_or(EngineStep::Done))
        }
    }

    #[test]
    fn a_side_question_uses_the_running_turns_snapshot_without_changing_its_journal() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let harness = &host.ready_ref().unwrap().harness;
        let workspace = dir.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        let task_id = "desk-side";
        let mut task = harness.create_task_in_folder(&workspace, task_id).unwrap();
        harness
            .journal()
            .append(
                task_id,
                None,
                "task.engine_changed",
                json!({
                    "to": "codex", "toAccount": "fixture-account", "toInstance": "codex-fixture",
                }),
            )
            .unwrap();
        harness.set_engine_limit("codex", Some(1)).unwrap();
        let snapshot =
            || serde_json::to_value(harness.journal().task_events(task_id).unwrap()).unwrap();
        let (ready, started) = mpsc::channel();
        let (finish, release) = mpsc::channel();
        let (captured, prompt) = mpsc::channel();
        std::thread::scope(|scope| {
            let running = scope.spawn(|| {
                harness
                    .run_turn(
                        &mut task,
                        "Active main request",
                        &mut Running {
                            ready,
                            finish: release,
                        },
                    )
                    .unwrap();
            });
            started.recv_timeout(Duration::from_secs(2)).unwrap();
            let before = snapshot();
            let error = host
                .side_question_with(task_id, "What is running?", |_, _, _, _, _, _| {
                    panic!("an occupied engine limit must not connect another engine")
                })
                .unwrap_err();
            assert!(error.contains("no free place"));
            harness.set_engine_limit("codex", Some(2)).unwrap();
            let answer = host
                .side_question_with(
                    task_id,
                    "What is running?",
                    |engine, account, instance, _, _, deadline| {
                        assert_eq!(engine.id(), "codex");
                        assert_eq!(account, "fixture-account");
                        assert_eq!(instance, Some("codex-fixture"));
                        assert!(deadline.remaining().unwrap() < Duration::from_secs(90));
                        Ok(Box::new(Answer {
                            captured,
                            step: Some(EngineStep::Say {
                                text: "Side answer for the operator".into(),
                            }),
                        }))
                    },
                )
                .unwrap();
            assert_eq!(answer, "Side answer for the operator");
            let prompt = prompt.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(prompt.contains("Active main request") && prompt.contains("What is running?"));
            assert!(prompt.contains("had not ended when the snapshot was taken"));
            assert!(
                snapshot() == before,
                "the side question changed the task journal"
            );
            finish.send(()).unwrap();
            running.join().unwrap();
        });
        harness.close_task(task).unwrap();
        let events = snapshot().to_string();
        assert!(events.contains("Active main request"));
        assert!(
            !events.contains("What is running?")
                && !events.contains("Side answer for the operator")
        );
    }

    #[test]
    fn a_tool_request_or_an_existing_budget_never_adds_side_question_events() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let journal = host.ready_ref().unwrap().harness.journal();
        let task_id = "side";
        journal
            .append(
                task_id,
                None,
                "task.created",
                json!({
                    "worktree": dir.path(), "engine": "claude",
                }),
            )
            .unwrap();
        let error = host
            .side_question_with(task_id, "Ask only", |_, _, _, _, _, _| {
                Ok(Box::new(ScriptedEngine::from_cells(&[
                    "print('never executed')",
                ])))
            })
            .unwrap_err();
        assert!(error.contains("a tool or interaction was refused"));
        assert_eq!(journal.task_events(task_id).unwrap().len(), 1);
        journal
            .append(task_id, None, "budget.set", json!({ "tokens": 100 }))
            .unwrap();
        let error = host
            .side_question_with(task_id, "Ask only", |_, _, _, _, _, _| {
                panic!("a budgeted task must not start an unmetered request")
            })
            .unwrap_err();
        assert!(error.contains("budget or turn limit"));
        assert_eq!(journal.task_events(task_id).unwrap().len(), 2);
    }
}
