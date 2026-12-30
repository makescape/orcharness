//! One short text of the operator rewritten by a model, away from any session: dictation is
//! cleaned up with it before it reaches a draft.

use crate::{engines, HarnessHost};
use engines::{AccountId, EngineChoice};
use orcharness_kernel_core::engine::{Engine, ModelChoice};
use orcharness_kernel_core::harness::AgentDeadline;
use orcharness_rpc::session::{
    RewriteTextAnswer, RewriteTextCall, REWRITE_CLAUDE_MODEL, REWRITE_SECONDS,
};
use std::sync::Mutex;
use std::time::Duration;

const LIMIT: Duration = Duration::from_secs(REWRITE_SECONDS);

/// One at a time: a second text waits for the first, never beside it on the account.
static REWRITING: Mutex<()> = Mutex::new(());

impl HarnessHost {
    /// Rewrite `call.text` as its instructions say. Nothing is journaled.
    pub fn rewrite_text(&self, call: &RewriteTextCall) -> Result<RewriteTextAnswer, String> {
        let ready = self.ready_ref()?;
        self.rewrite_text_with(call, |choice, model, deadline| {
            let account = match call.account.as_deref().filter(|id| !id.is_empty()) {
                Some(id) => AccountId::parse(id).map_err(|error| error.to_string())?,
                None => AccountId::default(),
            };
            let instance = call
                .instance
                .as_deref()
                .filter(|id| !id.is_empty())
                .map(crate::providers::InstanceId::parse)
                .transpose()?;
            let bound = self.bind_instance_read_only(choice, instance.as_ref(), &account)?;
            let (identity, _) = bound.identity(&ready.data_dir)?;
            // The request names no project; its engine is kept out of this empty folder too.
            let nowhere = tempfile::tempdir().map_err(|error| error.to_string())?;
            engines::connect_without_tools(
                choice,
                &identity,
                &ready.data_dir,
                nowhere.path(),
                &call.instructions,
                model,
                deadline,
            )
        })
    }

    fn rewrite_text_with(
        &self,
        call: &RewriteTextCall,
        connect: impl FnOnce(
            EngineChoice,
            &ModelChoice,
            &AgentDeadline,
        ) -> Result<Box<dyn Engine>, String>,
    ) -> Result<RewriteTextAnswer, String> {
        call.check()?;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let choice = EngineChoice::parse_on(&call.engine, &ready.data_dir)?;
        if !matches!(choice.id(), "codex" | "claude") {
            return Err(format!("{} does not rewrite texts", choice.name()));
        }
        let named = |value: &Option<String>| value.clone().filter(|value| !value.is_empty());
        let usual = (choice.id() == "claude").then(|| REWRITE_CLAUDE_MODEL.to_owned());
        let model = ModelChoice {
            model: named(&call.model).or(usual),
            effort: named(&call.effort).or_else(|| Some("low".into())),
            ..ModelChoice::default()
        };
        let _alone = REWRITING.lock().unwrap_or_else(|held| held.into_inner());
        let reply = ready
            .harness
            .rewrite_text(choice.id(), &call.prompt(), LIMIT, |deadline| {
                connect(choice, &model, deadline)
            })?;
        RewriteTextCall::answer(&reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_core::engine::{EngineError, EngineStep, ScriptedEngine, ToolResult};
    use serde_json::json;
    use std::sync::mpsc::{self, Sender};

    struct Reply(Option<String>, Sender<String>);

    impl Engine for Reply {
        fn name(&self) -> &str {
            "claude"
        }

        fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
            self.1.send(prompt.to_owned()).unwrap();
            Ok(())
        }

        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(self
                .0
                .take()
                .map_or(EngineStep::Done, |text| EngineStep::Say { text }))
        }
    }

    fn call(change: serde_json::Value) -> RewriteTextCall {
        let mut call =
            json!({"engine": "claude", "instructions": "Clean it", "text": " euh, corrige "});
        for (key, value) in change.as_object().unwrap() {
            call[key] = value.clone();
        }
        serde_json::from_value(call).unwrap()
    }

    #[test]
    fn a_text_is_rewritten_with_no_task_and_no_trace_of_it() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        let (sent, prompts) = mpsc::channel();
        let answer = host
            .rewrite_text_with(&call(json!({})), |choice, model, deadline| {
                assert_eq!(choice.id(), "claude");
                assert_eq!(model.model.as_deref(), Some(REWRITE_CLAUDE_MODEL));
                assert_eq!(model.effort.as_deref(), Some("low"));
                assert!(deadline.remaining().unwrap().as_secs() <= 30);
                let reply = "<text>\nCorrige.\n</text>".to_owned();
                Ok(Box::new(Reply(Some(reply), sent)))
            })
            .unwrap();
        assert_eq!(answer.text, "Corrige.");
        assert_eq!(prompts.recv().unwrap(), "<text>\neuh, corrige\n</text>");
        let journal = host.ready_ref().unwrap().harness.journal();
        assert!(journal.events_after(0, 10).unwrap().is_empty());
    }

    #[test]
    fn an_unusable_request_never_connects_an_engine() {
        let dir = tempfile::tempdir().unwrap();
        let host = HarnessHost::open(dir.path().join("data"));
        for (change, reason) in [
            (json!({"text": "  "}), "text: 1 to"),
            (json!({"text": "a".repeat(32 * 1024 + 1)}), "text: 1 to"),
            (json!({"instructions": ""}), "instructions: 1 to"),
            (json!({"engine": "grok"}), ""),
        ] {
            let error = host
                .rewrite_text_with(&call(change), |_, _, _| panic!("no engine is needed"))
                .unwrap_err();
            assert!(error.contains(reason), "{error}");
        }
        let error = host
            .rewrite_text_with(&call(json!({})), |_, _, _| {
                Ok(Box::new(ScriptedEngine::from_cells(&["print(1)"])))
            })
            .unwrap_err();
        assert!(
            error.contains("a tool or interaction was refused"),
            "{error}"
        );
    }
}
