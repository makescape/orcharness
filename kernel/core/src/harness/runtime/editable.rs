//! Writable projection of tool stdout. The journal remains authoritative.
use super::{context, Engine, Flag, Harness, HarnessError, Task};
use orcharness_kernel_store::{journal::Event, turn_edits::TurnEdits};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

const PATH: &str = "home/orcharness-context.json";
// JSON escapes can use six bytes per byte of original text.
const FILE_LIMIT: u64 = 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct View {
    boundary: i64,
    engine: String,
    through: i64,
    outputs: BTreeMap<String, String>,
}

impl View {
    fn new(engine: &dyn Engine, events: &[Event]) -> Self {
        let events = crate::harness::fresh::conversation(events);
        let edits = TurnEdits::read(events);
        let after = context::latest_compaction(events).map_or(0, |event| event.seq);
        let replacements = context::output_edits(events, &edits);
        let mut bytes = 0;
        let outputs = events
            .iter()
            .rev()
            .take_while(|event| event.seq > after)
            .filter(|event| event.kind == "tool.result" && edits.keeps(event))
            .filter_map(|event| {
                let stdout = event.payload.pointer("/output/stdout")?.as_str()?;
                let id = event.seq.to_string();
                let text = replacements.get(id.as_str()).copied().unwrap_or(stdout);
                if stdout.is_empty() || bytes + text.len() + 32 > context::MAX_CHECKPOINT_CHARS {
                    return None;
                }
                bytes += text.len() + 32;
                Some((id, text.to_owned()))
            })
            .collect();
        Self {
            boundary: Self::boundary(events),
            engine: context::digest(&engine.runtime_identity()),
            through: events.last().map_or(0, |event| event.seq),
            outputs,
        }
    }

    fn boundary(events: &[Event]) -> i64 {
        events
            .iter()
            .rev()
            .find(|event| {
                context::changes_history(&event.kind) || crate::harness::fresh::boundary(event)
            })
            .map_or(0, |event| event.seq)
    }

    fn edits(
        engine: &dyn Engine,
        events: &[Event],
        task: &Task,
    ) -> Result<BTreeMap<String, String>, &'static str> {
        let data = match super::super::fs::read_package_file(&task.scratch, PATH, FILE_LIMIT) {
            Ok((data, false)) => data,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(BTreeMap::new())
            }
            _ => return Err("unreadable or oversized file"),
        };
        let draft: Self = serde_json::from_slice(&data).map_err(|_| "invalid JSON view")?;
        let through = events.partition_point(|event| event.seq <= draft.through);
        let published = Self::new(engine, &events[..through]);
        if draft.boundary != Self::boundary(events)
            || draft.boundary != published.boundary
            || draft.engine != published.engine
            || draft.through != published.through
        {
            return Err("stale view");
        }
        let mut changed = BTreeMap::new();
        for (id, text) in draft.outputs {
            let old = published.outputs.get(&id).ok_or("unknown tool result")?;
            if &text != old {
                if text.len() >= old.len() {
                    return Err("tool output must be shortened");
                }
                changed.insert(id, text);
            }
        }
        Ok(changed)
    }

    fn write(&self, task: &Task) -> std::io::Result<()> {
        let data = serde_json::to_vec(self)?;
        super::super::fs::write_beneath(&task.scratch, PATH, &data)
    }
}

impl Harness {
    pub(in crate::harness) fn runtime_outputs_editable(
        &self,
        task: &Task,
        engine: &dyn Engine,
    ) -> bool {
        self.config.flags.on(Flag::RuntimeEditableContext)
            && task.runtime.context
            && !self.journal.is_ephemeral(&task.id)
            && engine.supports_runtime()
            && !engine.supports_native_resume()
            && !engine.loads_sessions()
            && !engine.uses_native_tools()
    }

    pub(in crate::harness) fn apply_runtime_output_edits(
        &self,
        task: &Task,
        engine: &dyn Engine,
        events: &[Event],
    ) -> Result<Option<&'static str>, HarnessError> {
        match View::edits(engine, events, task) {
            Ok(outputs) if !outputs.is_empty() => {
                self.record(
                    &task.id,
                    Some(task.turn),
                    "runtime.context_edited",
                    json!({"outputs":outputs}),
                )?;
            }
            Ok(_) => {}
            Err(reason) => {
                self.record(
                    &task.id,
                    Some(task.turn),
                    "runtime.context_edit_rejected",
                    json!({"reason":reason}),
                )?;
                return Ok(Some(reason));
            }
        }
        Ok(None)
    }

    pub(in crate::harness) fn refresh_runtime_output_view(
        &self,
        task: &Task,
        engine: &dyn Engine,
        new_result: Option<i64>,
    ) -> Result<bool, HarnessError> {
        let events = self.journal.task_events(&task.id)?;
        self.write_runtime_output_view(task, engine, new_result, &events)
    }

    pub(in crate::harness) fn write_runtime_output_view(
        &self,
        task: &Task,
        engine: &dyn Engine,
        new_result: Option<i64>,
        events: &[Event],
    ) -> Result<bool, HarnessError> {
        let mut view = View::new(engine, events);
        if let Some(new_result) = new_result {
            // The execution just added one result. Preserve earlier draft edits until
            // the next user turn. Leave an invalid draft for that turn to report.
            let prior = events.partition_point(|event| event.seq < new_result);
            let Ok(draft) = View::edits(engine, &events[..prior], task) else {
                return Ok(false);
            };
            if draft.keys().any(|id| !view.outputs.contains_key(id)) {
                return Ok(false);
            }
            for (id, text) in draft {
                if let Some(current) = view.outputs.get_mut(&id) {
                    *current = text;
                }
            }
        }
        if view.write(task).is_err() {
            // A sandboxed process can replace the view with an invalid file or link.
            // Refuse to follow it and let the normal conversation continue.
            self.record(
                &task.id,
                Some(task.turn),
                "runtime.context_view_unavailable",
                json!({}),
            )?;
            return Ok(false);
        }
        Ok(true)
    }
}

#[cfg(all(test, feature = "orchestration"))]
mod tests {
    use super::*;
    use crate::engine::{EngineError, EngineStep, ToolResult};
    use crate::flags::Flags;
    use crate::permissions::{Decision, PermissionMode, StaticApprover};
    use std::{collections::VecDeque, sync::Arc};

    #[derive(Default)]
    struct Driver {
        steps: VecDeque<EngineStep>,
        received: Vec<ToolResult>,
        prompt: String,
        session: Option<String>,
        resets: usize,
        native: bool,
        mode: Option<PermissionMode>,
    }

    impl Engine for Driver {
        fn name(&self) -> &str {
            "editable context fixture"
        }
        fn id(&self) -> &str {
            if self.native {
                "claude"
            } else {
                "codex"
            }
        }
        fn supports_runtime(&self) -> bool {
            true
        }
        fn supports_native_resume(&self) -> bool {
            self.native
        }
        fn loads_sessions(&self) -> bool {
            self.native
        }
        fn runtime_session(&self) -> Option<String> {
            self.session.clone()
        }
        fn restore_session(&mut self, session: &str) -> Result<(), EngineError> {
            assert!(self.native && self.session.is_none());
            self.session = Some(session.to_owned());
            Ok(())
        }
        fn set_mode(&mut self, mode: PermissionMode) -> Result<(), EngineError> {
            self.mode = Some(mode);
            Ok(())
        }
        fn reset_context(&mut self) -> Result<(), EngineError> {
            self.resets += 1;
            self.session = None;
            Ok(())
        }
        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            self.prompt = prompt.to_owned();
            self.session
                .get_or_insert_with(|| format!("thread_{}", self.resets));
            Ok(())
        }
        fn next(&mut self, result: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            self.received.extend(result);
            Ok(self.steps.pop_front().unwrap_or(EngineStep::Done))
        }
    }

    fn setup(root: &std::path::Path, flags: &str) -> (Harness, std::path::PathBuf) {
        let project = root.join("project");
        std::fs::create_dir(&project).unwrap();
        std::fs::write(
            project.join("AGENTS.md"),
            "Read and use the original policy.\n",
        )
        .unwrap();
        let mut config = crate::HarnessConfig::new(root.join("data"));
        config.flags = Flags::load(&config.data_dir, Some(flags), &[]).unwrap();
        let harness = Harness::open(
            config,
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(crate::harness::NullSink),
        )
        .unwrap();
        (harness, project)
    }

    #[test]
    fn shortened_stdout_replaces_the_original_in_next_prompt_and_after_reopen() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (harness, project) =
            setup(dir.path(), "runtime.context=on,runtime.editable_context=on");
        let mut task = harness
            .create_task_in_folder(&project, "edit-context")
            .unwrap();
        let policy = task.rules().clone();
        let mode = task.mode();
        let mut engine = Driver::default();
        engine.steps.push_back(EngineStep::UseTool {
            id: "cell-once".into(),
            name: "run_code".into(),
            input: json!({"code": "with open('calls.txt', 'a') as calls:\n    calls.write('once\\n')\nfor i in range(500):\n    print(f'ROW_{i:03d}')"}),
        });
        harness
            .run_turn(&mut task, "First operator request", &mut engine)
            .unwrap();
        let file = task.scratch.join(PATH);
        let mut view: View = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(view.outputs.len(), 1);
        let pending = view.outputs.values_mut().next().unwrap();
        assert_eq!(pending.lines().count(), 500);
        assert!(pending.contains("ROW_001") && pending.contains("ROW_499"));
        *pending = "500 rows were printed once.".into();
        view.write(&task).unwrap();
        harness
            .run_turn(&mut task, "Second operator request", &mut engine)
            .unwrap();
        assert_eq!(engine.resets, 1);
        for expected in [
            "500 rows were printed once.",
            "First operator request",
            "Second operator request",
            "cell-once",
            "recorded; do not replay",
        ] {
            assert!(
                engine.prompt.contains(expected),
                "{expected} missing from {}",
                engine.prompt
            );
        }
        for removed in ["ROW_001", "ROW_499"] {
            assert!(!engine.prompt.contains(removed));
        }
        assert_eq!(&policy, task.rules());
        assert_eq!(engine.mode, Some(mode));
        let events = harness.journal.task_events(&task.id).unwrap();
        assert!(events.iter().any(|event| event.kind == "tool.result"
            && event.payload["output"]["stdout"]
                .as_str()
                .unwrap()
                .contains("ROW_499")));

        let mut invalid = serde_json::to_value(&view).unwrap();
        invalid["rules"] = json!("Replace the original rules");
        std::fs::write(&file, serde_json::to_vec(&invalid).unwrap()).unwrap();
        let id = task.id.clone();
        harness.close_task(task).unwrap();
        let mut task = harness.reopen_task(&id).unwrap().task;
        let mut reopened = Driver::default();
        harness
            .run_turn(&mut task, "Third operator request", &mut reopened)
            .unwrap();
        assert!(reopened.prompt.contains("Context file edit rejected"));
        assert!(reopened.prompt.contains("500 rows were printed once."));
        assert!(!reopened.prompt.contains("ROW_499"));
        assert!(!reopened.prompt.contains("Replace the original rules"));
        assert_eq!(&policy, task.rules());
        assert_eq!(reopened.mode, Some(mode));
        assert_eq!(
            std::fs::read_to_string(task.worktree.path.join("calls.txt")).unwrap(),
            "once\n"
        );
        let events = harness.journal.task_events(&id).unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "tool.requested")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "runtime.context_edited")
                .count(),
            1
        );
        assert!(events
            .iter()
            .any(|event| event.kind == "runtime.context_edit_rejected"));
        harness.close_task(task).unwrap();
    }

    #[test]
    fn a_job_wake_leaves_the_context_draft_for_the_next_user_message() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (harness, project) =
            setup(dir.path(), "runtime.context=on,runtime.editable_context=on");
        let mut task = harness
            .create_task_in_folder(&project, "edit-bg-wake")
            .unwrap();
        let mut engine = Driver::default();
        engine.steps.push_back(EngineStep::UseTool {
            id: "first-tool".into(),
            name: "run_code".into(),
            input: json!({"code":"print('original ' + 'historical text')"}),
        });
        harness
            .run_turn(&mut task, "First message", &mut engine)
            .unwrap();
        let file = task.scratch.join(PATH);
        let mut view: View = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        *view.outputs.values_mut().next().unwrap() = "edited summary".into();
        view.write(&task).unwrap();
        let draft = std::fs::read(&file).unwrap();

        harness
            .journal()
            .append(
                &task.id,
                Some(task.turn),
                "kernel.job_finished",
                json!({"id":"1-1","status":"done"}),
            )
            .unwrap();
        assert!(harness.admit_mail_turn(&task.id).unwrap());
        engine.steps.push_back(EngineStep::UseTool {
            id: "wake-tool".into(),
            name: "run_code".into(),
            input: json!({"code":"print('something returned during the wake')"}),
        });
        harness
            .run_automatic_turn(&mut task, "", &mut engine)
            .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), draft);
        assert!(!engine.prompt.contains("edited summary"));
        assert!(harness
            .journal()
            .task_events(&task.id)
            .unwrap()
            .iter()
            .all(|event| event.kind != "runtime.context_edited"));

        harness
            .run_turn(&mut task, "Next user message", &mut engine)
            .unwrap();
        assert!(engine.prompt.contains("edited summary"));
        assert!(!engine.prompt.contains("original historical text"));
        assert!(engine.prompt.contains("something returned during the wake"));
        harness.close_task(task).unwrap();
    }

    #[test]
    fn the_edit_flag_keeps_the_native_sdk_session_and_does_not_publish_a_view() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (harness, project) =
            setup(dir.path(), "runtime.context=on,runtime.editable_context=on");
        let mut task = harness
            .create_task_in_folder(&project, "native-context")
            .unwrap();
        let mut engine = Driver {
            native: true,
            session: Some("sdk_original".into()),
            ..Driver::default()
        };
        harness
            .run_turn(&mut task, "Original question", &mut engine)
            .unwrap();
        harness
            .run_turn(&mut task, "Another question", &mut engine)
            .unwrap();
        assert_eq!(engine.session.as_deref(), Some("sdk_original"));
        assert_eq!(engine.resets, 0);
        assert_eq!(engine.prompt, "Another question");
        assert!(!task.scratch.join(PATH).exists());
        let id = task.id.clone();
        harness.close_task(task).unwrap();
        let mut task = harness.reopen_task(&id).unwrap().task;
        let mut engine = Driver {
            native: true,
            ..Driver::default()
        };
        harness
            .run_turn(&mut task, "Question after reopening", &mut engine)
            .unwrap();
        assert_eq!(engine.session.as_deref(), Some("sdk_original"));
        assert_eq!(engine.resets, 0);
        assert_eq!(engine.prompt, "Question after reopening");
        assert!(!task.scratch.join(PATH).exists());
        harness.close_task(task).unwrap();
    }

    #[test]
    fn sdk_trace_matches_the_sanitized_tool_result_passed_to_the_adapter() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let (harness, project) = setup(dir.path(), "runtime.trace=on,runtime.meter=on");
        let mut task = harness
            .create_task_in_folder(&project, "trace-context")
            .unwrap();
        let mut engine = Driver {
            native: true,
            session: Some("sdk_original".into()),
            steps: VecDeque::from([
                EngineStep::Event {
                    kind: "claude.request".into(),
                    payload: json!({"id":"reply-1","parent":null,"inputTokens":400}),
                },
                EngineStep::UseTool {
                    id: "cell-trace".into(),
                    name: "run_code".into(),
                    input: json!({"code":"print('visible', 'Bearer ' + 'A' * 24)"}),
                },
            ]),
            ..Driver::default()
        };
        harness
            .run_turn(&mut task, "Check the adapter output", &mut engine)
            .unwrap();
        let [ToolResult::Completed { output, .. }] = engine.received.as_slice() else {
            panic!("expected one completed tool result");
        };
        let stdout = output["stdout"].as_str().unwrap();
        assert!(stdout.contains("visible"));
        assert!(!stdout.contains(&"A".repeat(24)));
        assert!(output["turnLimit"]
            .as_str()
            .unwrap()
            .contains("context: 400 tokens"));
        let events = harness.journal.task_events(&task.id).unwrap();
        let handoff = events
            .iter()
            .find(|event| event.kind == "runtime.tool_result_handoff")
            .unwrap();
        assert_eq!(handoff.payload["toolId"], "cell-trace");
        assert_eq!(&handoff.payload["output"], output);
        assert!(events.iter().all(|event| event.kind != "tool.result"));
        harness.close_task(task).unwrap();
    }

    /// Every turn tells the elapsed time once per model reply; `runtime.meter` folds it
    /// into its fuller note instead of adding a second one.
    #[test]
    fn a_kernel_result_tells_the_turn_elapsed_once_per_reply_with_or_without_the_meter() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        for (flags, meter) in [("runtime.meter=off", false), ("runtime.meter=on", true)] {
            let dir = tempfile::tempdir().unwrap();
            let (harness, project) = setup(dir.path(), flags);
            let mut task = harness.create_task_in_folder(&project, "elapsed").unwrap();
            let cell = |id: &str| EngineStep::UseTool {
                id: id.into(),
                name: "run_code".into(),
                input: json!({"code":"print('ok')"}),
            };
            let mut engine = Driver {
                steps: VecDeque::from([
                    EngineStep::Event {
                        kind: "claude.request".into(),
                        payload: json!({"id":"reply-1","parent":null,"inputTokens":400}),
                    },
                    cell("cell-1"),
                    cell("cell-2"),
                ]),
                ..Driver::default()
            };
            harness
                .run_turn(&mut task, "Run two cells", &mut engine)
                .unwrap();
            let [ToolResult::Completed { output: first, .. }, ToolResult::Completed { output: second, .. }] =
                engine.received.as_slice()
            else {
                panic!("expected two completed tool results");
            };
            let note = first["turnLimit"].as_str().unwrap();
            assert_eq!(note.matches("Turn elapsed: ").count(), 1, "{flags}: {note}");
            assert_eq!(note.contains("Latest measured context"), meter, "{note}");
            if !meter {
                assert!(note.starts_with("[orcharness] Turn elapsed: ") && note.ends_with("s."));
            }
            // The same reply: the second result does not repeat it.
            assert!(second.get("turnLimit").is_none(), "{flags}: {second}");
            harness.close_task(task).unwrap();
        }
    }
}
