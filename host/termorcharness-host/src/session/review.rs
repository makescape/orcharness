//! Apply caller-owned review settings between turns, on the task's owning thread.
use crate::attachments::Turn;
use termorcharness_core::{Harness, Task};

pub(super) fn configure(harness: &Harness, task: &Task, turn: &mut Turn) -> Result<(), String> {
    if (turn.review.is_some() || turn.request_review) && !task.runtime_options().verify {
        return Err("activer la vérification expérimentale pour programmer une revue".into());
    }
    if let Some(config) = turn.review.take() {
        harness
            .configure_review(task, &config)
            .map_err(|e| e.to_string())?;
    }
    if turn.request_review {
        harness.request_review(task).map_err(|e| e.to_string())?;
    }
    Ok(())
}
