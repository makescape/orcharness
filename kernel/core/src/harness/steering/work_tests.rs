//! Messages given while the host works for the turn: a cell, a card, sub-agents. The engine
//! is a fixture, everything else is real: the turn, its journal, the Python kernel.
use super::Steering;
use crate::engine::{
    Engine, EngineError, EngineStep, SteeringLine, SteeringPoll, SteeringResult, ToolResult,
};
use crate::harness::{AgentSource, Harness, HarnessConfig, HarnessError, NullSink, Reopened, Task};
use crate::permissions::{Answer, Approver, Card, Decision, StaticApprover};
use crate::questions::{Question, QuestionAnswers, QuestionRequest};
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A provider that takes messages at any time and gives them to its model with its next
/// request, as Claude Code and Codex do.
#[derive(Default)]
struct Provider {
    steps: VecDeque<EngineStep>,
    waiting: Waiting,
    /// It takes messages from its receive loop only, as every engine did.
    polled_only: bool,
    /// What it answers to a message, once its turn is over for it.
    refuses: Option<SteeringResult>,
    /// What the model read with each request: the prompt, then each tool's result, with the
    /// messages that waited.
    requests: Vec<(String, Vec<String>)>,
}

/// The messages the provider took and its model did not read yet.
type Waiting = Arc<Mutex<Vec<String>>>;

/// Until the provider took a message: what holds the host's work in these tests.
fn held(waiting: &Waiting) -> bool {
    let until = Instant::now() + Duration::from_secs(20);
    while waiting.lock().unwrap().is_empty() {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    true
}

impl Provider {
    fn new(steps: impl IntoIterator<Item = EngineStep>) -> Self {
        Self {
            steps: steps.into_iter().collect(),
            ..Self::default()
        }
    }

    fn request(&mut self, input: String) {
        let waited = std::mem::take(&mut *self.waiting.lock().unwrap());
        self.requests.push((input, waited));
    }
}

impl Engine for Provider {
    fn name(&self) -> &str {
        "provider fixture"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.request(prompt.to_owned());
        Ok(())
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.next_with_steering(last, &mut |_| Ok(()))
    }

    fn supports_steering(&self) -> bool {
        true
    }

    fn steering_line(&self) -> Option<SteeringLine> {
        (!self.polled_only).then(|| self.line())
    }

    fn next_with_steering(
        &mut self,
        last: Option<ToolResult>,
        poll: &mut SteeringPoll<'_>,
    ) -> Result<EngineStep, EngineError> {
        if let Some(result) = last {
            self.request(match result {
                ToolResult::Completed { output, .. } => output.to_string(),
                ToolResult::Denied { reason, .. } => reason,
            });
        }
        let line = self.line();
        poll(&mut |text| line(text))?;
        if let Some(step) = self.steps.pop_front() {
            return Ok(step);
        }
        // What came with its last answer: the provider goes on with it.
        if !self.waiting.lock().unwrap().is_empty() {
            self.request(String::new());
        }
        Ok(EngineStep::Done)
    }
}

impl Provider {
    fn line(&self) -> SteeringLine {
        let (waiting, refuses) = (Arc::clone(&self.waiting), self.refuses);
        Box::new(move |text| {
            if let Some(refusal) = refuses {
                return refusal;
            }
            waiting.lock().unwrap().push(text.to_owned());
            SteeringResult::Steered
        })
    }

    /// Every message its model read, in order.
    fn read(&self) -> Vec<&str> {
        self.requests
            .iter()
            .flat_map(|(_, waited)| waited.iter().map(String::as_str))
            .collect()
    }
}

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    harness: Harness,
}

impl Fixture {
    #[track_caller]
    fn new(approver: impl Approver + 'static) -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip("Python 3 required");
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(approver),
            Arc::new(NullSink),
        )
        .unwrap();
        Some(Self {
            _dir: dir,
            root,
            harness,
        })
    }

    fn allowing() -> Option<Self> {
        Self::new(StaticApprover(Decision::Allow))
    }

    fn task(&self, id: &str) -> Task {
        self.harness.create_task_in_folder(&self.root, id).unwrap()
    }

    fn kinds(&self, id: &str) -> Vec<String> {
        let events = self.harness.journal().task_events(id).unwrap();
        events.into_iter().map(|event| event.kind).collect()
    }

    fn payloads(&self, id: &str, kind: &str) -> Vec<Value> {
        let events = self.harness.journal().task_events(id).unwrap();
        events
            .into_iter()
            .filter(|event| event.kind == kind)
            .map(|event| event.payload)
            .collect()
    }

    /// Runs a turn while `client` speaks to it from another thread, as the host's RPC does.
    fn turn<T: Send>(
        &self,
        task: &mut Task,
        engine: &mut Provider,
        client: impl FnOnce(&Steering) -> T + Send,
    ) -> (Result<(), HarnessError>, T) {
        let steering = task.turn_control().steering();
        std::thread::scope(|scope| {
            let client = scope.spawn(move || client(&steering));
            let ran = self.harness.run_turn(task, "Do it", engine).map(drop);
            (ran, client.join().unwrap())
        })
    }

    fn wait_for(&self, id: &str, kind: &str) {
        let until = Instant::now() + Duration::from_secs(60);
        while !self.kinds(id).iter().any(|seen| seen == kind) {
            assert!(Instant::now() < until, "no {kind} in {:?}", self.kinds(id));
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

fn cell(id: &str, code: &str) -> EngineStep {
    EngineStep::UseTool {
        id: id.into(),
        name: "run_code".into(),
        input: json!({ "code": code }),
    }
}

/// The steering events of the journal, in their order.
fn journaled(kinds: &[String]) -> Vec<&str> {
    kinds
        .iter()
        .filter_map(|kind| kind.strip_prefix("turn.steer"))
        .collect()
}

/// The defect: the request waited 2 s for the engine's receive loop, which a running tool
/// holds, then expired as `busy`.
#[test]
fn a_message_given_during_a_tool_longer_than_the_wait_is_read_right_after_it() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("long-tool");
    let mut engine = Provider::new([cell("c1", "import time; time.sleep(4); 'slept'")]);
    let (ran, (result, took, kinds)) = fixture.turn(&mut task, &mut engine, |steering| {
        fixture.wait_for("long-tool", "kernel.started");
        let asked = Instant::now();
        let result = steering.submit(1, "Only about app.py.".into());
        (result, asked.elapsed(), fixture.kinds("long-tool"))
    });
    ran.unwrap();
    assert_eq!(result, SteeringResult::Steered);
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert!(!kinds.iter().any(|kind| kind == "tool.result"), "{kinds:?}");
    assert_eq!(engine.requests.len(), 2, "{:?}", engine.requests);
    assert!(engine.requests[1].0.contains("slept"));
    assert_eq!(engine.requests[1].1, ["Only about app.py."]);
    let kinds = fixture.kinds("long-tool");
    assert_eq!(journaled(&kinds), ["_requested", "ed", "_confirmed"]);
    assert_eq!(kinds.iter().filter(|k| *k == "turn.started").count(), 1);
    fixture.harness.close_task(task).unwrap();
}

/// The user's answer to a card or a question comes after the message.
struct Hesitates(Waiting);

impl Approver for Hesitates {
    fn decide(&self, _card: &Card) -> Answer {
        assert!(held(&self.0), "no message while the card waited");
        Decision::Allow.into()
    }

    fn ask(&self, request: &QuestionRequest, _: &dyn Fn() -> bool) -> QuestionAnswers {
        assert!(held(&self.0), "no message while the question waited");
        let answer = |question: &Question| (question.id.clone(), vec!["Yes".to_owned()]);
        request.questions.iter().map(answer).collect()
    }
}

#[test]
fn a_message_given_while_a_card_or_a_question_waits_is_read_right_after_it() {
    let waiting = Waiting::default();
    let Some(fixture) = Fixture::new(Hesitates(Arc::clone(&waiting))) else {
        return;
    };
    // A protected file the project had: a card.
    std::fs::write(fixture.root.join(".env"), "A=1\n").unwrap();
    let write = "orcharness.write_file('.env', 'A=2\\n'); 'written'";
    let question = EngineStep::Question {
        id: "q1".into(),
        questions: vec![Question {
            id: "0".into(),
            header: "Sure".into(),
            question: "Sure?".into(),
            multi_select: false,
            options: Vec::new(),
        }],
    };
    for (id, step, asked, answer) in [
        ("card", cell("c1", write), "permission.card", "written"),
        ("question", question, "question.asked", "Yes"),
    ] {
        let mut task = fixture.task(id);
        let mut engine = Provider::new([step]);
        engine.waiting = Arc::clone(&waiting);
        let (ran, result) = fixture.turn(&mut task, &mut engine, |steering| {
            fixture.wait_for(id, asked);
            steering.submit(1, "In German.".into())
        });
        ran.unwrap();
        assert_eq!(result, SteeringResult::Steered, "{id}");
        assert_eq!(engine.requests.len(), 2, "{id}: {:?}", engine.requests);
        let (output, read) = &engine.requests[1];
        assert!(output.contains(answer), "{id}: {output}");
        assert_eq!(read, &["In German."], "{id}");
        assert_eq!(
            journaled(&fixture.kinds(id)),
            ["_requested", "ed", "_confirmed"]
        );
        fixture.harness.close_task(task).unwrap();
    }
}

/// Sub-agents that end once the main agent's provider took the message.
struct Delegates(Waiting);

impl AgentSource for Delegates {
    fn connect(
        &self,
        _: &str,
        _: &std::path::Path,
        _: &str,
        _: Option<&str>,
    ) -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(SubAgent {
            waiting: Arc::clone(&self.0),
            said: false,
        }))
    }

    fn home_engine(&self) -> &str {
        "codex"
    }
}

struct SubAgent {
    waiting: Waiting,
    said: bool,
}

impl Engine for SubAgent {
    fn name(&self) -> &str {
        "sub-agent fixture"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        assert!(!prompt.contains("In German."), "{prompt}");
        Ok(())
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if std::mem::replace(&mut self.said, true) {
            return Ok(EngineStep::Done);
        }
        let text = match held(&self.waiting) {
            true => "reviewed",
            false => "no message came",
        };
        Ok(EngineStep::Say { text: text.into() })
    }
}

#[test]
fn a_message_given_while_sub_agents_work_goes_to_the_main_agent_after_them() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("agents");
    let mut engine = Provider::new([EngineStep::UseTool {
        id: "d1".into(),
        name: "delegate".into(),
        input: json!({ "agents": [{ "engine": "codex", "title": "Review", "prompt": "Read" }] }),
    }]);
    task.set_agents(Arc::new(Delegates(Arc::clone(&engine.waiting))));
    let (ran, result) = fixture.turn(&mut task, &mut engine, |steering| {
        fixture.wait_for("agents", "agent.started");
        steering.submit(1, "In German.".into())
    });
    ran.unwrap();
    assert_eq!(result, SteeringResult::Steered);
    let (output, read) = &engine.requests[1];
    assert!(output.contains("reviewed"), "{output}");
    assert_eq!(read, &["In German."]);
    fixture.harness.close_task(task).unwrap();
}

/// The provider got the message, then the user stopped the turn: said, never played. While
/// the stopped tool ends, a message is refused as after the turn.
#[test]
fn a_stop_right_after_a_message_says_it_and_never_plays_it() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("stopped");
    let control = task.turn_control();
    let admitted = control.admit();
    let mut engine = Provider::new([cell("c1", "import time; time.sleep(3)")]);
    let (ran, results) = fixture.turn(&mut task, &mut engine, |steering| {
        fixture.wait_for("stopped", "kernel.started");
        let first = steering.submit(1, "Translate it".into());
        assert!(control.stop_admitted("stopped by the user"));
        (first, steering.submit(1, "Too late".into()))
    });
    drop(admitted);
    assert!(
        matches!(&ran, Err(HarnessError::Stopped(reason)) if reason == "stopped by the user"),
        "{ran:?}"
    );
    assert_eq!(
        results,
        (SteeringResult::Steered, SteeringResult::Unavailable)
    );
    assert!(engine.read().is_empty(), "{:?}", engine.requests);
    assert_eq!(
        journaled(&fixture.kinds("stopped")),
        ["_requested", "ed", "_unconfirmed"]
    );
    let told = &fixture.payloads("stopped", "turn.steer_unconfirmed")[0];
    assert_eq!(told["preview"], "Translate it");
    // The next turn goes without it.
    let mut next = Provider::new([]);
    fixture
        .harness
        .run_turn(&mut task, "Go on", &mut next)
        .unwrap();
    assert!(next.read().is_empty());
    assert!(!next.requests[0].0.contains("Translate it"));
    fixture.harness.close_task(task).unwrap();
}

#[test]
fn messages_given_in_a_row_during_one_tool_keep_their_order() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("in-a-row");
    let mut engine = Provider::new([cell("c1", "import time; time.sleep(3)")]);
    let (ran, results) = fixture.turn(&mut task, &mut engine, |steering| {
        fixture.wait_for("in-a-row", "kernel.started");
        ["In German.", "And short."].map(|text| steering.submit(1, text.into()))
    });
    ran.unwrap();
    assert_eq!(results, [SteeringResult::Steered; 2]);
    assert_eq!(engine.requests[1].1, ["In German.", "And short."]);
    assert_eq!(
        journaled(&fixture.kinds("in-a-row")),
        [
            "_requested",
            "ed",
            "_requested",
            "ed",
            "_confirmed",
            "_confirmed"
        ]
    );
    fixture.harness.close_task(task).unwrap();
}

/// The cell fails, or takes the Python kernel with it: the message stands all the same.
#[test]
fn a_failed_cell_or_a_dead_kernel_loses_no_message() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("fails");
    for (turn, code, seen) in [
        (
            1,
            "import time; time.sleep(3); raise ValueError('broken')",
            "broken",
        ),
        (2, "import os, time; time.sleep(3); os._exit(1)", "kernel"),
    ] {
        let mut engine = Provider::new([cell("c1", code), cell("c2", "'alive'")]);
        let (ran, result) = fixture.turn(&mut task, &mut engine, |steering| {
            while fixture.payloads("fails", "tool.requested").len() < 2 * turn - 1 {
                std::thread::sleep(Duration::from_millis(10));
            }
            steering.submit(turn as u32, "In German.".into())
        });
        ran.unwrap();
        assert_eq!(result, SteeringResult::Steered, "turn {turn}");
        let (output, read) = &engine.requests[1];
        assert!(output.contains(seen), "turn {turn}: {output}");
        assert_eq!(read, &["In German."], "turn {turn}");
        assert!(engine.requests[2].0.contains("alive"), "turn {turn}");
        assert_eq!(engine.read(), ["In German."], "turn {turn}");
    }
    assert_eq!(fixture.payloads("fails", "turn.steer_confirmed").len(), 2);
    fixture.harness.close_task(task).unwrap();
}

/// Messages all along short cells and past the turn's end. Each one is read once when
/// `steered` was answered, never otherwise.
#[test]
fn a_message_that_crosses_the_end_of_a_tool_or_of_the_turn_is_read_once_or_refused() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("crossing");
    for turn in 1..=6 {
        let cells = (0..4).map(|n| cell(&format!("c{n}"), "import time; time.sleep(0.02)"));
        let mut engine = Provider::new(cells);
        let (ran, answers) = fixture.turn(&mut task, &mut engine, |steering| {
            while fixture.payloads("crossing", "turn.prompt_accepted").len() < turn {
                std::thread::yield_now();
            }
            let mut answers = Vec::new();
            loop {
                let text = format!("message {}", answers.len());
                let answer = steering.submit(turn as u32, text.clone());
                answers.push((text, answer));
                if answer == SteeringResult::Unavailable && answers.len() > 1 {
                    return answers;
                }
            }
        });
        ran.unwrap();
        let steered: Vec<_> = answers
            .iter()
            .filter(|(_, answer)| *answer == SteeringResult::Steered)
            .map(|(text, _)| text.as_str())
            .collect();
        assert!(!steered.is_empty(), "turn {turn}");
        assert_eq!(engine.read(), steered, "turn {turn}");
    }
    let count = |kind| fixture.payloads("crossing", kind).len();
    assert_eq!(count("turn.steered"), count("turn.steer_confirmed"));
    assert_eq!(count("turn.steer_unconfirmed"), 0);
    fixture.harness.close_task(task).unwrap();
}

/// What the provider does not take is never `steered`: its refusal, or nobody to ask.
#[test]
fn a_message_the_provider_does_not_take_is_refused_and_never_read() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let mut task = fixture.task("refused");
    for (turn, refuses, polled_only, events) in [
        (
            1,
            Some(SteeringResult::Rejected),
            false,
            vec!["_requested", "_refused"],
        ),
        (2, None, true, vec!["_requested", "_refused"]),
    ] {
        let mut engine = Provider::new([cell("c1", "import time; time.sleep(3)")]);
        (engine.refuses, engine.polled_only) = (refuses, polled_only);
        let (ran, result) = fixture.turn(&mut task, &mut engine, |steering| {
            while fixture.payloads("refused", "tool.requested").len() < turn {
                std::thread::sleep(Duration::from_millis(10));
            }
            steering.submit(turn as u32, "In German.".into())
        });
        ran.unwrap();
        assert_eq!(result, refuses.unwrap_or(SteeringResult::Busy));
        assert!(engine.read().is_empty(), "{:?}", engine.requests);
        assert_eq!(journaled(&fixture.kinds("refused")), events, "turn {turn}");
    }
    fixture.harness.close_task(task).unwrap();
}

/// The host dies during the tool: one message with the provider, one that was leaving. The
/// session that reopens says both, and no model gets them from the harness.
#[test]
fn messages_cut_by_the_end_of_the_host_are_said_once_and_never_sent_again() {
    let Some(fixture) = Fixture::allowing() else {
        return;
    };
    let task = fixture.task("host-cut");
    let write = |kind: &str, payload| {
        let harness = &fixture.harness;
        harness.record("host-cut", Some(1), kind, payload).unwrap();
    };
    write("turn.started", json!({ "consigne": "Start" }));
    let mut active = Steering::default().open(&fixture.harness, "host-cut", 1, true);
    let (reply, _answer) = std::sync::mpsc::channel();
    let request = super::Request {
        id: Arc::new(()),
        text: "Translate it".into(),
        reply,
    };
    active
        .deliver(request, &mut |_| SteeringResult::Steered)
        .unwrap();
    write("turn.steer_requested", json!({ "text": "And short" }));
    // No destructor runs in a process that dies.
    std::mem::forget(active);
    drop(task);
    let Reopened { task, recap } = fixture.harness.reopen_task("host-cut").unwrap();
    assert!(!recap.contains("Translate it") && !recap.contains("And short"));
    let unconfirmed = fixture.payloads("host-cut", "turn.steer_unconfirmed");
    assert_eq!(unconfirmed.len(), 1);
    assert_eq!(unconfirmed[0]["preview"], "Translate it");
    let refused = fixture.payloads("host-cut", "turn.steer_refused");
    assert_eq!(
        refused,
        [json!({ "status": "uncertain", "preview": "And short" })]
    );
    fixture.harness.close_task(task).unwrap();
    // Reopened again, they are not said twice.
    let Reopened { task, .. } = fixture.harness.reopen_task("host-cut").unwrap();
    assert_eq!(
        journaled(&fixture.kinds("host-cut")),
        ["_requested", "ed", "_requested", "_unconfirmed", "_refused"]
    );
    fixture.harness.close_task(task).unwrap();
}
