//! The limit of tool calls in a turn (`HarnessConfig::max_tool_calls`): the last calls
//! say how many remain, the call past it is not run, the turn is checkpointed and fails
//! with `reason: tool_call_limit`, and the next message of the same task runs.
use crate::support::{git, python, repo, tempdir, Collect};
use serde_json::json;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use termorcharness::engine::{
    render_result_with_note, Engine, EngineError, EngineStep, ToolResult,
};
use termorcharness::harness::LimitCheckpoint;
use termorcharness::permissions::{Decision, StaticApprover};
use termorcharness::{Harness, HarnessConfig, HarnessError};

fn open(dir: &Path, max_tool_calls: usize) -> Harness {
    let mut config = HarnessConfig::new(dir.join("data"));
    config.python = python();
    config.max_tool_calls = max_tool_calls;
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

/// Writes one file per call, `calls` times a turn, and keeps what the model read back.
struct Looping {
    calls: usize,
    /// Code of the first call instead of a file write.
    first: Option<String>,
    queue: VecDeque<EngineStep>,
    read: Vec<String>,
    prompts: Vec<String>,
}

impl Looping {
    fn new(calls: usize) -> Self {
        Self {
            calls,
            first: None,
            queue: VecDeque::new(),
            read: Vec::new(),
            prompts: Vec::new(),
        }
    }
}

impl Engine for Looping {
    fn name(&self) -> &str {
        "looping"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.prompts.push(consigne.to_owned());
        let turn = self.prompts.len();
        self.queue = (1..=self.calls)
            .map(|n| EngineStep::UseTool {
                id: format!("t{turn}-{n}"),
                name: "run_code".into(),
                input: json!({ "code": match (&self.first, n) {
                    (Some(code), 1) => code.clone(),
                    _ => format!("termorcharness.write_file('t{turn}-{n}.txt', 'x')"),
                } }),
            })
            .collect();
        self.queue.push_back(EngineStep::Say {
            text: format!("tour {turn} fini"),
        });
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            self.read.push(render_result_with_note(&result).1);
        }
        Ok(self.queue.pop_front().unwrap_or(EngineStep::Done))
    }
}

#[test]
fn the_last_calls_are_warned_and_the_call_past_the_limit_stops_the_turn_after_its_checkpoint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), 7);
    let mut task = harness.create_task(&repo, "limit-1", "HEAD").unwrap();
    let mut engine = Looping::new(8);
    let error = harness
        .run_turn(&mut task, "Boucle", &mut engine)
        .unwrap_err();
    assert!(
        matches!(
            error,
            HarnessError::StepLimit(
                7,
                LimitCheckpoint::Created {
                    jobs_running: false
                }
            )
        ),
        "{error}"
    );
    let said = error.to_string();
    assert!(
        said.contains("7 appels d'outil")
            && said.contains("dans le checkpoint du tour")
            && said.contains("Envoie un message"),
        "{said}"
    );

    // Seven results reached the model; the first two say nothing of the limit, only the
    // elapsed time every result carries here (the fixture names no model reply).
    assert_eq!(engine.read.len(), 7, "{:?}", engine.read);
    for (n, text) in engine.read.iter().enumerate() {
        let left = 7 - (n + 1);
        assert!(
            text.contains("--- turn limit ---\n[termorcharness] Turn elapsed: "),
            "{text}"
        );
        let noted = text.contains("(limit 7 per turn)");
        assert_eq!(noted, left < 5, "call {}: {text}", n + 1);
        if left > 1 && noted {
            assert!(
                text.contains(&format!("{left} tool calls left in this turn (limit 7")),
                "{text}"
            );
        }
    }
    assert!(
        engine.read[5].contains("1 tool call left"),
        "{}",
        engine.read[5]
    );
    assert!(
        engine.read[6].contains("That was the last tool call of this turn"),
        "{}",
        engine.read[6]
    );
    // The note comes after the cell's own output.
    assert!(engine.read[6].ends_with("continue it with a new message."));

    let events = harness.journal().task_events("limit-1").unwrap();
    let kinds: Vec<&str> = events.iter().map(|e| e.kind.as_str()).collect();
    // The eighth call never ran, nor was it journaled as asked.
    assert_eq!(kinds.iter().filter(|k| **k == "kernel.result").count(), 7);
    assert!(!events
        .iter()
        .any(|e| e.kind == "tool.requested" && e.payload["toolId"] == "t1-8"));
    assert!(!task.worktree.path.join("t1-8.txt").exists());
    let at = |kind: &str| kinds.iter().rposition(|k| *k == kind).unwrap();
    assert!(at("checkpoint.created") < at("turn.failed"), "{kinds:?}");
    let failed = &events
        .iter()
        .rfind(|e| e.kind == "turn.failed")
        .unwrap()
        .payload;
    assert_eq!(failed["reason"], "tool_call_limit");
    // The checkpoint keeps what the seven calls wrote.
    let checkpoint = events
        .iter()
        .rfind(|e| e.kind == "checkpoint.created")
        .unwrap()
        .payload["commit"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        git(&repo, &["show", &format!("{checkpoint}:t1-7.txt")]),
        "x"
    );

    // The next message of the same task is a new turn, with its own count.
    engine.calls = 2;
    engine.read.clear();
    let summary = harness
        .run_turn(&mut task, "Continue", &mut engine)
        .unwrap();
    assert_eq!((summary.turn, summary.executed), (2, 2));
    assert_eq!(summary.messages, ["tour 2 fini"]);
    assert!(
        engine.read.iter().all(|text| !text.contains("per turn)")),
        "{:?}",
        engine.read
    );
}

/// The limit's checkpoint is an ordinary end-of-turn checkpoint: a background command
/// outlives it, and the message says so instead of promising the work is all kept.
// `/bin/sh`, and background commands have no Windows backend yet (docs/agents/kernel-jobs.md).
#[cfg(not(windows))]
#[test]
fn a_background_command_still_running_at_the_limit_is_said() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path(), 3);
    let mut task = harness.create_task(&repo, "limit-job", "HEAD").unwrap();
    let mut engine = Looping::new(4);
    engine.first = Some(
        "job = termorcharness.start_job(['/bin/sh', '-c', 'sleep 3; echo late > late.txt'])".into(),
    );
    let error = harness
        .run_turn(&mut task, "Boucle", &mut engine)
        .unwrap_err();
    assert!(
        matches!(
            error,
            HarnessError::StepLimit(3, LimitCheckpoint::Created { jobs_running: true })
        ),
        "{error}"
    );
    assert!(
        error
            .to_string()
            .contains("une commande de fond tournait encore"),
        "{error}"
    );
    let events = harness.journal().task_events("limit-job").unwrap();
    let failed = &events
        .iter()
        .rfind(|e| e.kind == "turn.failed")
        .unwrap()
        .payload;
    assert_eq!(failed["reason"], "tool_call_limit");
    assert!(failed["error"]
        .as_str()
        .unwrap()
        .contains("commande de fond"));
}

/// Asks native permissions in a row; `confirmed`: whether it says its own tools stopped.
struct Native {
    calls: usize,
    confirmed: bool,
    queue: VecDeque<EngineStep>,
}

impl Engine for Native {
    fn name(&self) -> &str {
        "native"
    }

    fn uses_native_tools(&self) -> bool {
        true
    }

    fn execution_confirmed_stopped(&self) -> bool {
        self.confirmed
    }

    fn start_turn(&mut self, _consigne: &str) -> Result<(), EngineError> {
        self.queue = (1..=self.calls)
            .map(|n| EngineStep::NativePermission {
                id: format!("n{n}"),
                name: "native.read".into(),
                input: json!({ "resources": ["a.txt"] }),
                exit: false,
            })
            .collect();
        Ok(())
    }

    fn next(&mut self, _last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        Ok(self.queue.pop_front().unwrap_or(EngineStep::Done))
    }
}

/// On the native path the message says what became of the checkpoint: made once the
/// engine confirms its tools stopped, skipped otherwise.
#[test]
fn a_native_turn_at_the_limit_says_whether_its_checkpoint_was_made() {
    if python().is_none() {
        return;
    }
    for (confirmed, expected, said) in [
        (
            true,
            LimitCheckpoint::Created {
                jobs_running: false,
            },
            "dans le checkpoint du tour",
        ),
        (
            false,
            LimitCheckpoint::Unconfirmed,
            "Aucun checkpoint : l'arrêt des outils du moteur n'est pas confirmé",
        ),
    ] {
        let dir = tempdir();
        let repo = repo(dir.path());
        let harness = open(dir.path(), 2);
        let mut task = harness.create_task(&repo, "limit-native", "HEAD").unwrap();
        let mut engine = Native {
            calls: 3,
            confirmed,
            queue: VecDeque::new(),
        };
        let error = harness.run_turn(&mut task, "Lis", &mut engine).unwrap_err();
        assert!(
            matches!(error, HarnessError::StepLimit(2, kept) if kept == expected),
            "{error}"
        );
        assert!(error.to_string().contains(said), "{error}");
        let events = harness.journal().task_events("limit-native").unwrap();
        let failed = &events
            .iter()
            .rfind(|e| e.kind == "turn.failed")
            .unwrap()
            .payload;
        assert!(failed["error"].as_str().unwrap().contains(said));
        let checkpointed = events.iter().any(|e| e.kind == "checkpoint.created");
        assert_eq!(checkpointed, confirmed);
    }
}
