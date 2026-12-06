//! User-facing messages explicitly sent by the root kernel.
use super::Harness;
use super::Skills;
use crate::flags::Flag;
use crate::secret_values::SecretValues;

impl Harness {
    pub(super) fn explicit_messages_enabled(&self) -> bool {
        self.config.flags.on(Flag::KernelExplicitMessages)
    }
}

pub(super) const INSTRUCTIONS: &str = "Only `run_code` can send your messages to the user. Call `termorcharness.say(text)` for progress, questions or other interim messages, and call `termorcharness.say(text, final=True)` with your complete answer in a successful cell before ending every turn. The harness ignores ordinary assistant text. Use Python output to inspect data yourself and keep it out of the chat.";

/// After an engine error the session survives (`Engine::continuable_failure`): what the next
/// turn asks. The cut response never ran its tool call, so the model checks before redoing.
/// The same for a reviewer: it only inspects, so it resumes its review (auxiliary sessions,
/// built with the experimental loop only).
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_REVIEW_AFTER_FAILURE: &str = "An API error ended your last response before it finished (a response longer than the output limit, or an overloaded service). A cell that response was still writing never ran. Continue your review from what you have already observed, then send your report.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_SUMMARY_AFTER_FAILURE: &str = "An API error ended your last response. Continue the historical summary under the original requirements and send the summary.";
pub(super) const CONTINUE_AFTER_FAILURE: &str = "An API error ended your last response before it finished (a response longer than the output limit, or an overloaded service). A tool call that response was still writing never ran. Check the current state of the files first, then continue the task; if the response was long, split large writes across several smaller cells.";

/// Sent, before the user's request, to the new session that follows a turn every model refused.
pub(super) const RESTART_AFTER_REFUSAL: &str = "A previous session on this request ended on a model refusal. Its work is already in the working directory and the Python kernel: check what is done, then do everything that remains in this session, without redoing what is done, and give your final answer only once the request is complete: a list of what is still missing is not an answer.";

pub(super) const CONTINUE_TASK_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Nothing ran in that response. Continue the task now with `run_code` in small, verified steps.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_REVIEW_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Continue your read-only review in small steps. Inspect any missing evidence with the read-only kernel, then return the requested verdict and report.";
#[cfg(feature = "orchestration")]
pub(super) const CONTINUE_SUMMARY_AFTER_CUT: &str = "Your response hit the output limit and was cut off. Continue the historical summary in smaller steps and return it under the original requirements.";

pub(super) const REQUEST_FINAL: &str = "Your turn ended without a final message. Send the complete answer to the user's request now with `termorcharness.say(text, final=True)` in a `run_code` cell. Ordinary assistant text will be ignored.";

#[derive(Default)]
pub(in crate::harness) struct ExplicitMessages {
    pub progress: Vec<String>,
    pub final_message: Option<String>,
    pub plan: Option<String>,
}

pub(super) fn masked_message(text: &str, values: &SecretValues) -> String {
    values.sanitize(text).text
}

/// The user's message as its engine gets it: `/skill:name args` becomes the skill's
/// instructions, then `args` ([`Skills::expand`]); any other message, or a skill the
/// task does not have, goes as written. The journal keeps the message as written.
pub(super) fn expand_skill_command(skills: &Skills, consigne: &str) -> String {
    let Some(command) = consigne.strip_prefix("/skill:") else {
        return consigne.to_owned();
    };
    let (name, args) = command
        .split_once(char::is_whitespace)
        .unwrap_or((command, ""));
    skills
        .expand(name, args)
        .unwrap_or_else(|| consigne.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::Declarations;
    use std::path::Path;

    fn write(root: &Path, name: &str, header: &str) {
        let path = root.join(format!(".claude/skills/{name}/SKILL.md"));
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text = format!(
            "---\nname: {name}\ndescription: Does {name}.\n{header}---\n# {name}\n\nStep one of {name}.\n"
        );
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_skill_command_reaches_the_engine_as_the_skill_s_instructions() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "review", "");
        write(root, "deploy", "disable-model-invocation: true\n");
        let skills = Skills::resolve(root, &Declarations::read(root).items, &[], &[]);

        let sent = expand_skill_command(&skills, "/skill:review x");
        assert!(sent.starts_with("<skill name=\"review\" path=\".claude/skills/review\">"));
        assert!(sent.contains("Step one of review.") && !sent.contains("description:"));
        assert!(sent.ends_with("</skill>\n\nx"), "{sent}");
        assert!(expand_skill_command(&skills, "/skill:review").ends_with("</skill>"));
        // A skill the task does not have, or no command: as written.
        assert_eq!(
            expand_skill_command(&skills, "/skill:other x"),
            "/skill:other x"
        );
        assert_eq!(expand_skill_command(&skills, "review x"), "review x");

        // Hidden from the model, which can neither see nor load it; the user's command brings it.
        let block = skills.block().unwrap();
        assert!(block.contains("name=\"review\"") && !block.contains("deploy"));
        assert!(skills.open("deploy").unwrap_err().contains("review"));
        assert!(expand_skill_command(&skills, "/skill:deploy now").contains("Step one of deploy."));
        assert_eq!(
            skills.journal()["skills"][0]["disable_model_invocation"],
            true
        );
    }
}
