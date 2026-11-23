//! User-facing messages explicitly sent by the root kernel.
use super::Harness;
use crate::flags::Flag;
use crate::secret_values::SecretValues;

impl Harness {
    pub(super) fn explicit_messages_enabled(&self) -> bool {
        self.config.flags.on(Flag::KernelExplicitMessages)
    }
}

pub(super) const INSTRUCTIONS: &str = "Only `run_code` can send your messages to the user. Call `escape.say(text)` for progress, questions or other interim messages, and call `escape.say(text, final=True)` with your complete answer in a successful cell before ending every turn. The harness ignores ordinary assistant text. Use Python output to inspect data yourself and keep it out of the chat.";

/// After an engine error the session survives (`Engine::continuable_failure`): what the next
/// turn asks. The cut response never ran its tool call, so the model checks before redoing.
/// The same for a reviewer: it only inspects, so it resumes its review (auxiliary sessions,
/// built with the experimental loop only).
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_REVIEW_AFTER_FAILURE: &str = "An API error ended your last response before it finished (a response longer than the output limit, or an overloaded service). A cell that response was still writing never ran. Continue your review from what you have already observed, then send your report.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_SUMMARY_AFTER_FAILURE: &str = "An API error ended your last response. Continue the historical summary under the original requirements and send the summary.";
/// Sent once per turn, when the model first ends a turn in which it acted (`runtime.self_check`).
pub(super) const SELF_CHECK: &str = "Before you finish, audit the current state against the user objective, requirement by requirement. Run fresh checks now rather than relying on earlier output: every file, path, format, name, number and constraint the objective states, and the edge cases they imply. Fix whatever fails or is missing. Then end your turn with your final answer and say which checks you ran.";
pub(super) const CONTINUE_AFTER_FAILURE: &str = "An API error ended your last response before it finished (a response longer than the output limit, or an overloaded service). A tool call that response was still writing never ran. Check the current state of the files first, then continue the task; if the response was long, split large writes across several smaller cells.";

pub(super) const CONTINUE_TASK_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Nothing ran in that response. Continue the task now with `run_code` in small, verified steps.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_REVIEW_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Continue your read-only review in small steps. Inspect any missing evidence with the read-only kernel, then return the requested verdict and report.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_SUMMARY_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Continue the historical summary in smaller steps and return it under the original requirements.";

pub(super) const REQUEST_FINAL: &str = "Your turn ended without a final message. Send the complete answer to the user's request now with `escape.say(text, final=True)` in a `run_code` cell. Ordinary assistant text will be ignored.";

#[derive(Default)]
pub(in crate::harness) struct ExplicitMessages {
    pub progress: Vec<String>,
    pub final_message: Option<String>,
}

pub(super) fn masked_message(text: &str, values: &SecretValues) -> String {
    let masked = values.mask(text);
    escape_store::redact::redact(masked.as_ref().map_or(text, |(text, _)| text.as_str()))
}
