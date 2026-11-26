//! Completion review and bounded correction cycles.
use super::super::{CompletionStatus, Harness, HarnessError, Task};
use crate::engine::Engine;
use serde_json::json;
#[derive(Default)]
pub(super) struct ReviewLoop {
    pub status: Option<CompletionStatus>,
    pub cycle: u8,
    pub previous: Option<String>,
}
impl Harness {
    pub(super) fn review_cycle(
        &self,
        task: &mut Task,
        engine: &mut dyn Engine,
        consigne: &str,
        messages: &[String],
        review: &mut ReviewLoop,
    ) -> Result<bool, HarnessError> {
        let cycle = review.cycle;
        let assessment = self.verify_candidate(task, engine, consigne, messages, cycle)?;
        review.status = Some(assessment.status);
        let Some(correction) = assessment.correction else {
            return Ok(false);
        };
        if cycle >= assessment.max_corrections
            || review.previous.as_ref() == Some(&assessment.fingerprint)
        {
            review.status = Some(CompletionStatus::CorrectionsExhausted);
            self.record(&task.id,Some(task.turn),"verification.stopped",json!({"reason":if cycle>=assessment.max_corrections {"correction_limit"} else {"no_progress"},"cycle":cycle,"limit":assessment.max_corrections}))?;
            return Ok(false);
        }
        review.previous = Some(assessment.fingerprint);
        review.cycle += 1;
        self.record(
            &task.id,
            Some(task.turn),
            "runtime.continued",
            json!({"cycle":review.cycle}),
        )?;
        self.budget_left(task)?;
        self.check_runtime_room(task, &correction)?;
        engine.continue_turn(&correction)?;
        task.spend.start_turn();
        Ok(true)
    }
}
