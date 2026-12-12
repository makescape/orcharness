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
    /// Explicit title or default inferred from an active user turn.
    pub title: Option<String>,
    /// Whether the newest archive event marks the session archived.
    pub archived: bool,
}

impl SessionMetadata {
    /// Reads title and archive status from this task's ordered journal.
    pub fn read(events: &[Event]) -> Self {
        let title = explicit_title(events).or_else(|| {
            let edits = TurnEdits::read(events);
            events
                .iter()
                .filter(|e| e.kind == "turn.started" && edits.keeps(e))
                .filter_map(|e| e.payload["consigne"].as_str())
                .find_map(|prompt| prompt.lines().map(str::trim).find(|line| !line.is_empty()))
        });
        Self {
            title: title.map(str::to_owned),
            archived: events
                .iter()
                .rev()
                .find(|e| e.kind == "task.archive_set")
                .is_some_and(|e| e.payload["archived"] == true),
        }
    }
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
