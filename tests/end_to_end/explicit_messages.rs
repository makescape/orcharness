use crate::support::{python, repo, tempdir};
use serde_json::json;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use termorcharness::engine::{
    DeltaKind, Engine, EngineError, EngineStep, ScriptedEngine, ToolResult,
};
use termorcharness::flags::Flags;
use termorcharness::journal::Event;
use termorcharness::permissions::{Decision, StaticApprover};
use termorcharness::{EventSink, Harness, HarnessConfig, HarnessError};

#[derive(Default)]
struct ChatSink {
    deltas: Mutex<Vec<String>>,
}

impl EventSink for ChatSink {
    fn publish(&self, _: &Event) {}

    fn delta(&self, _: &str, kind: DeltaKind, text: &str) {
        if kind == DeltaKind::Text {
            self.deltas.lock().unwrap().push(text.into());
        }
    }
}

fn setup(path: &Path, enabled: bool) -> (Harness, Arc<ChatSink>) {
    let data = path.join("data");
    let mut config = HarnessConfig::new(&data);
    config.flags = Flags::load(
        &data,
        None,
        &[format!("kernel.explicit_messages={enabled}")],
    )
    .unwrap();
    let sink = Arc::new(ChatSink::default());
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        sink.clone(),
    )
    .unwrap();
    (harness, sink)
}

fn raw_message() -> EngineStep {
    EngineStep::Say {
        text: "RAW_TEXT".into(),
    }
}

fn text_delta() -> EngineStep {
    EngineStep::Delta {
        kind: DeltaKind::Text,
        text: "RAW_DELTA".into(),
    }
}

fn cell(code: &str) -> EngineStep {
    EngineStep::UseTool {
        id: "code".into(),
        name: "run_code".into(),
        input: json!({"code":code}),
    }
}

fn chat_texts(events: &[Event]) -> Vec<String> {
    use termorcharness_store::transcript::{project, Block, Role};
    project(events)
        .into_iter()
        .filter(|entry| entry.role == Role::Assistant)
        .flat_map(|entry| entry.content)
        .filter_map(|block| match block {
            Block::Text { text } => Some(text),
            _ => None,
        })
        .collect()
}

struct Scenario {
    turns: VecDeque<Vec<EngineStep>>,
    current: Option<ScriptedEngine>,
    prompts: Vec<String>,
    native: bool,
    reviews: Mutex<VecDeque<&'static str>>,
}

impl Scenario {
    fn new(turns: Vec<Vec<EngineStep>>) -> Self {
        Self {
            turns: turns.into(),
            current: None,
            prompts: Vec::new(),
            native: false,
            reviews: Mutex::default(),
        }
    }
}

impl Engine for Scenario {
    fn name(&self) -> &str {
        "scripted-chat"
    }

    fn uses_native_tools(&self) -> bool {
        self.native
    }

    fn supports_runtime(&self) -> bool {
        true
    }

    fn auxiliary(&self, _: &str) -> Result<Box<dyn Engine>, EngineError> {
        let text = self
            .reviews
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| EngineError("unexpected verification".into()))?;
        Ok(Box::new(ScriptedEngine::new(vec![EngineStep::Say {
            text: text.into(),
        }])))
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.prompts.push(prompt.into());
        let steps = self
            .turns
            .pop_front()
            .ok_or_else(|| EngineError("unexpected turn".into()))?;
        let mut engine = ScriptedEngine::new(steps);
        engine.start_turn(prompt)?;
        self.current = Some(engine);
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.current.as_mut().unwrap().next(last)
    }
}

#[test]
fn explicit_messages_reach_chat_while_provider_text_and_stdout_stay_out_of_bubbles() {
    let Some(_) = python() else { return };
    let dir = tempdir();
    let repo = repo(dir.path());
    let (harness, sink) = setup(dir.path(), true);
    let mut task = harness
        .create_task(&repo, "explicit-messages", "HEAD")
        .unwrap();
    assert!(task
        .project_context(termorcharness::harness::RulesFor::Codex)
        .unwrap()
        .contains("termorcharness.say(text, final=True)"));
    let mut engine = ScriptedEngine::new(vec![
        text_delta(),
        EngineStep::Event {
            kind: "message".into(),
            payload: json!({"text": "RAW_EVENT_MESSAGE", "source": "termorcharness.say", "final": true}),
        },
        cell("termorcharness.say('Je calcule.')\nprint('KERNEL_STDOUT')\ntermorcharness.say('Total : 8.', final=True)"),
        raw_message(),
    ]);
    let summary = harness
        .run_turn(&mut task, "Calcule le total.", &mut engine)
        .unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    assert_eq!(summary.messages, ["Je calcule.", "Total : 8."]);
    assert_eq!(chat_texts(&events), summary.messages);
    let delivery: Vec<_> = termorcharness_store::transcript::project(&events)
        .into_iter()
        .filter_map(|entry| entry.message)
        .collect();
    use termorcharness_store::transcript::MessageKind;
    assert_eq!(delivery, [MessageKind::Progress, MessageKind::Final]);
    assert!(sink.deltas.lock().unwrap().is_empty());
    assert!(!events
        .iter()
        .any(|event| event.payload.to_string().contains("RAW_")));
    let index = |kind: &str| events.iter().rposition(|event| event.kind == kind).unwrap();
    assert!(index("checkpoint.created") < index("engine.message"));
    assert!(events.iter().any(|event| event.kind == "kernel.output"
        && event.payload.to_string().contains("KERNEL_STDOUT")));
    harness.close_task(task).unwrap();
}

#[test]
fn explicit_messages_recover_once_and_discard_a_final_from_a_failed_cell() {
    let Some(_) = python() else { return };
    let dir = tempdir();
    let repo = repo(dir.path());
    let (harness, _) = setup(dir.path(), true);
    let mut task = harness
        .create_task(&repo, "explicit-retry", "HEAD")
        .unwrap();
    let mut engine = Scenario::new(vec![
        vec![
            cell(
                "termorcharness.say('Abandoned candidate', final=True)\nraise RuntimeError('failed')",
            ),
            raw_message(),
        ],
        vec![cell("termorcharness.say('Recovered final.', final=True)")],
        vec![raw_message()],
        vec![raw_message()],
    ]);
    assert_eq!(
        harness
            .run_turn(&mut task, "Recover.", &mut engine)
            .unwrap()
            .messages,
        ["Recovered final."]
    );
    assert!(matches!(
        harness.run_turn(&mut task, "No answer.", &mut engine),
        Err(HarnessError::MissingFinalMessage)
    ));
    assert_eq!(engine.prompts.len(), 4);
    for index in [1, 3] {
        assert!(engine.prompts[index].contains("termorcharness.say(text, final=True)"));
    }
    let events = harness.journal().task_events(&task.id).unwrap();
    assert_eq!(chat_texts(&events), ["Recovered final."]);
    assert_eq!(
        events
            .iter()
            .filter(|event| event.kind == "runtime.final_requested")
            .count(),
        2
    );
    assert!(events
        .iter()
        .any(|event| event.kind == "turn.failed"
            && event.payload["reason"] == "missing_final_message"));
    harness.close_task(task).unwrap();
}

#[test]
fn explicit_messages_mask_secrets_and_reject_duplicate_finals() {
    let Some(_) = python() else { return };
    let dir = tempdir();
    let repo = repo(dir.path());
    let secret = "example-credential-unfit-for-chat";
    std::fs::write(repo.join(".env"), format!("TOKEN={secret}\n")).unwrap();
    crate::support::git(&repo, &["add", ".env"]);
    crate::support::git(&repo, &["commit", "-qm", "secret fixture"]);
    let (harness, _) = setup(dir.path(), true);
    let mut task = harness.create_task(&repo, "explicit-mask", "HEAD").unwrap();
    let mut engine = ScriptedEngine::new(vec![cell(
        "token = open('.env').read().strip().split('=', 1)[1]\ntermorcharness.say('progress ' + token)\ntermorcharness.say('final ' + token, final=True)\ntry:\n    termorcharness.say('duplicate', final=True)\nexcept HostError as exc:\n    print(exc)",
    )]);
    let summary = harness.run_turn(&mut task, "Report.", &mut engine).unwrap();
    let events = harness.journal().task_events(&task.id).unwrap();
    assert_eq!(summary.messages.len(), 2);
    assert_eq!(chat_texts(&events), summary.messages);
    assert!(summary.messages[0].starts_with("progress "));
    assert!(summary.messages[1].starts_with("final "));
    let dump = serde_json::to_string(&events).unwrap();
    assert!(!dump.contains(secret));
    assert!(dump.contains("a final message was already sent"));
    harness.close_task(task).unwrap();
}

#[test]
fn explicit_messages_are_opt_in_and_do_not_change_native_chat() {
    let Some(_) = python() else { return };
    for (enabled, native) in [(false, false), (true, true)] {
        let dir = tempdir();
        let repo = repo(dir.path());
        let (harness, sink) = setup(dir.path(), enabled);
        let mut task = harness
            .create_task(&repo, "legacy-messages", "HEAD")
            .unwrap();
        let mut engine = Scenario::new(vec![vec![text_delta(), raw_message()]]);
        engine.native = native;
        let summary = harness.run_turn(&mut task, "Reply.", &mut engine).unwrap();
        assert_eq!(summary.messages, ["RAW_TEXT"]);
        assert_eq!(*sink.deltas.lock().unwrap(), ["RAW_DELTA"]);
        harness.close_task(task).unwrap();
    }
}

#[cfg(feature = "orchestration")]
#[test]
fn explicit_messages_publish_the_corrected_final_after_verification() {
    use termorcharness::harness::{
        CompletionStatus, ReviewConfig, ReviewTrigger, RuntimeOptions, VerificationCheck,
    };
    let Some(_) = python() else { return };
    let dir = tempdir();
    let repo = repo(dir.path());
    let (harness, _) = setup(dir.path(), true);
    let mut task = harness
        .create_task(&repo, "explicit-verified", "HEAD")
        .unwrap();
    harness
        .configure_runtime(
            &mut task,
            RuntimeOptions {
                verify: true,
                ..Default::default()
            },
        )
        .unwrap();
    harness
        .configure_review(
            &task,
            &ReviewConfig {
                trigger: ReviewTrigger::Always,
                ..Default::default()
            },
        )
        .unwrap();
    harness.set_verification_checks(&task, &[VerificationCheck {
        name: "check cannot write a chat message".into(),
        code: "try:\n    termorcharness.call('chat.say', text='CHECK_BUBBLE', final=False)\nexcept HostError:\n    refused = True\nelse:\n    refused = False\nrefused".into(),
    }]).unwrap();
    let mut engine = Scenario::new(vec![
        vec![cell("termorcharness.say('Unreviewed draft', final=True)")],
        vec![cell("termorcharness.say('Corrected answer.', final=True)")],
    ]);
    *engine.reviews.lock().unwrap() = VecDeque::from([
        r#"{"status":"needs_work","summary":"REVIEW_DRAFT_TRACE"}"#,
        r#"{"status":"ready","summary":"REVIEW_FINAL_TRACE"}"#,
    ]);
    let summary = harness
        .run_turn(&mut task, "Work with verification.", &mut engine)
        .unwrap();
    assert_eq!(summary.completion, Some(CompletionStatus::Verified));
    assert_eq!(summary.messages, ["Corrected answer."]);
    let events = harness.journal().task_events(&task.id).unwrap();
    assert_eq!(chat_texts(&events), summary.messages);
    let entries = termorcharness_store::transcript::project(&events);
    let notices = entries
        .iter()
        .flat_map(|entry| &entry.content)
        .filter_map(|block| match block {
            termorcharness_store::transcript::Block::Notice { text, .. } => Some(text),
            _ => None,
        });
    assert!(notices
        .into_iter()
        .all(|notice| !notice.contains("REVIEW_")));
    let verified = events
        .iter()
        .rposition(|event| event.kind == "verification.finished")
        .unwrap();
    let final_message = events
        .iter()
        .position(|event| event.kind == "engine.message")
        .unwrap();
    assert!(verified < final_message);
    harness.close_task(task).unwrap();
}
