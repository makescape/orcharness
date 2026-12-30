//! Session titles and archive state projected from the journal.

use super::{Harness, HarnessError};
use orcharness_kernel_store::{
    journal::{Event, JournalError},
    turn_edits::TurnEdits,
};
use serde_json::json;

pub(super) const MAX_TITLE_CHARS: usize = 120;

/// Effective display title and archive state reconstructed for one session.
#[derive(Default)]
pub struct SessionMetadata {
    /// Explicit title, the worker's own mission, or the first active user turn.
    pub title: Option<String>,
    /// Whether the newest archive event marks the session archived.
    pub archived: bool,
}

impl SessionMetadata {
    /// Reads title and archive status from this task's ordered journal.
    pub fn read(events: &[Event]) -> Self {
        let title = explicit_title(events)
            .or_else(|| worker_title(events))
            .map(str::to_owned)
            .or_else(|| {
                let edits = TurnEdits::read(events);
                events
                    .iter()
                    .filter(|e| e.kind == "turn.started" && edits.keeps(e))
                    .find_map(first_instruction)
            });
        Self {
            title,
            archived: events
                .iter()
                .rev()
                .find(|e| e.kind == "task.archive_set")
                .is_some_and(|e| e.payload["archived"] == true),
        }
    }
}

/// The first line the user wrote, or the names of the files sent without a word: the sentence
/// that lists them is written for the model, not by the user.
fn first_instruction(turn: &Event) -> Option<String> {
    let files: Vec<&str> = turn.payload["editorAttachments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|file| file["name"].as_str())
        .collect();
    let written = turn.payload["editorPrompt"].as_str();
    if !files.is_empty() && written.is_some_and(|text| text.trim().is_empty()) {
        return Some(files.join(", "));
    }
    turn.payload["consigne"]
        .as_str()?
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

/// A worker keeps its own creation event when its coordinator is deleted.
/// Never derive its name from another session or from its task id.
fn worker_title(events: &[Event]) -> Option<&str> {
    let created = events.iter().find(|e| e.kind == "task.created")?;
    let worker = &created.payload["worker"];
    let coordinator = worker["coordinator"].as_str()?;
    if coordinator.trim().is_empty() || coordinator == created.task_id {
        return None;
    }
    let title = worker["title"].as_str()?.trim();
    (!title.is_empty()
        && title.chars().count() <= MAX_TITLE_CHARS
        && !title.chars().any(char::is_control))
    .then_some(title)
}

pub(super) fn explicit_title(events: &[Event]) -> Option<&str> {
    events.iter().rev().find_map(|e| {
        (e.kind == "task.title_set")
            .then(|| e.payload["title"].as_str())
            .flatten()
    })
}

impl Harness {
    /// Validates and records an explicit display title.
    pub fn set_task_title(&self, task_id: &str, title: &str) -> Result<(), HarnessError> {
        self.write_task_title(task_id, title, false)
    }

    pub(super) fn write_task_title(
        &self,
        task_id: &str,
        title: &str,
        automatic: bool,
    ) -> Result<(), HarnessError> {
        let title = title.trim();
        if title.is_empty() || title.chars().count() > MAX_TITLE_CHARS {
            return Err(HarnessError::SessionMetadata(format!(
                "the title must hold 1 to {MAX_TITLE_CHARS} characters"
            )));
        }
        let _metadata = self
            .session_metadata
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let events = self
            .journal
            .task_kinds(&[task_id], &["task.created", "task.title_set"])?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(JournalError::TaskMissing.into());
        }
        if !automatic || explicit_title(&events).is_none() {
            self.record(
                task_id,
                None,
                "task.title_set",
                json!({"title":title,"automatic":automatic}),
            )?;
        }
        Ok(())
    }

    /// Updates the session's archived status when the task exists.
    pub fn set_task_archived(&self, task_id: &str, archived: bool) -> Result<(), HarnessError> {
        let events = self
            .journal
            .task_kinds(&[task_id], &["task.created", "task.archive_set"])?;
        if !events.iter().any(|e| e.kind == "task.created") {
            return Err(JournalError::TaskMissing.into());
        }
        if SessionMetadata::read(&events).archived != archived {
            self.record(
                task_id,
                None,
                "task.archive_set",
                json!({"archived":archived}),
            )?;
        }
        Ok(())
    }
}

#[cfg(all(test, feature = "orchestration"))]
mod tests {
    use super::*;
    use crate::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
    use crate::flags::{Flag, Flags};
    use crate::permissions::{Decision, StaticApprover};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[test]
    fn dev_ins_228_worker_title_survives_without_parent_and_a_rename_wins() {
        let created = Event {
            seq: 1,
            ts_ms: 0,
            task_id: "desk-synthetic-w1".into(),
            turn: None,
            kind: "task.created".into(),
            payload: json!({"worker": {"coordinator": "desk-synthetic", "title": "Somme"}}),
        };
        let prompt = Event {
            seq: 2,
            turn: Some(1),
            kind: "turn.started".into(),
            payload: json!({"consigne": "Modify a synthetic file"}),
            ..created.clone()
        };
        let renamed = Event {
            seq: 3,
            kind: "task.title_set".into(),
            payload: json!({"title": "My calculation"}),
            ..created.clone()
        };
        let mut events = vec![created, prompt];
        assert_eq!(
            SessionMetadata::read(&events).title.as_deref(),
            Some("Somme")
        );
        events.push(renamed);
        assert_eq!(
            SessionMetadata::read(&events).title.as_deref(),
            Some("My calculation")
        );
        events.pop();
        for marker in [
            serde_json::Value::Null,
            json!({"coordinator":"desk-synthetic", "title":" "}),
            json!({"title":"Unverified"}),
            json!({"coordinator":"desk-synthetic-w1", "title":"Wrong parent"}),
        ] {
            events[0].payload["worker"] = marker;
            assert_eq!(
                SessionMetadata::read(&events).title.as_deref(),
                Some("Modify a synthetic file")
            );
        }
    }

    #[test]
    fn dev_ins_309_files_sent_without_a_word_give_their_names_as_title() {
        let title = |payload| {
            SessionMetadata::read(&[Event {
                seq: 1,
                ts_ms: 0,
                task_id: "desk-synthetic".into(),
                turn: Some(1),
                kind: "turn.started".into(),
                payload,
            }])
            .title
        };
        let listed = "Look at the files attached by the user, in the task folder:\n- a/voice.wav";
        let files = json!([{"name": "voice.wav"}, {"name": "plan.png"}]);
        assert_eq!(
            title(json!({"consigne": listed, "editorPrompt": " ", "editorAttachments": files}))
                .as_deref(),
            Some("voice.wav, plan.png")
        );
        assert_eq!(
            title(json!({
                "consigne": "Fix the button\n\nFiles attached by the user, in the task folder:\n- a/plan.png",
                "editorPrompt": "Fix the button", "editorAttachments": files,
            }))
            .as_deref(),
            Some("Fix the button")
        );
        assert_eq!(
            title(json!({"consigne": "\n  Run the tests\nthen stop"})).as_deref(),
            Some("Run the tests")
        );
    }

    struct TitleFixture {
        harness: Arc<Harness>,
        manual_during_auxiliary: Option<&'static str>,
        calls: Arc<AtomicUsize>,
    }

    impl Engine for TitleFixture {
        fn name(&self) -> &str {
            "title fixture"
        }

        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }

        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(EngineStep::Done)
        }

        fn auxiliary(&self, _: &str) -> Result<Box<dyn Engine>, EngineError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Some(task) = self.manual_during_auxiliary {
                self.harness.set_task_title(task, "Manual title").unwrap();
            }
            Ok(Box::new(ScriptedEngine::new(vec![
                EngineStep::Say {
                    text: "  Suggested title  \nMore text".into(),
                },
                EngineStep::Done,
            ])))
        }
    }

    #[test]
    fn auto_titles_are_opt_in_and_never_overwrite_a_title_set_during_generation() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let mut config = crate::HarnessConfig::new(data.clone());
        assert!(!config.flags.on(Flag::SessionAutoTitle));
        config.flags = Flags::load(&data, None, &["session.auto_title".into()]).unwrap();
        let harness = Arc::new(
            Harness::open(
                config,
                Arc::new(StaticApprover(Decision::Deny {
                    reason: "test".into(),
                })),
                Arc::new(super::super::NullSink),
            )
            .unwrap(),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        for (task_id, manual, title) in [
            ("desk-auto-title", None, "Suggested title"),
            (
                "desk-manual-title",
                Some("desk-manual-title"),
                "Manual title",
            ),
        ] {
            let folder = project.join(task_id);
            std::fs::create_dir(&folder).unwrap();
            let mut task = harness.create_task_in_folder(&folder, task_id).unwrap();
            let mut engine = TitleFixture {
                harness: harness.clone(),
                manual_during_auxiliary: manual,
                calls: calls.clone(),
            };
            harness
                .run_turn(&mut task, "Original request", &mut engine)
                .unwrap();
            harness.run_turn(&mut task, "Next", &mut engine).unwrap();
            let events = harness.journal().task_events(task_id).unwrap();
            let titles: Vec<_> = events
                .iter()
                .filter(|e| e.kind == "task.title_set")
                .collect();
            assert_eq!(titles.len(), 1);
            assert_eq!(titles[0].payload["title"], title);
            assert_eq!(titles[0].payload["automatic"], manual.is_none());
            harness.close_task(task).unwrap();
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}
