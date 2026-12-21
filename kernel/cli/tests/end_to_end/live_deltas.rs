//! What the window shows while a model streams (`EventSink::delta`) is masked as a
//! stream: a known value or a token of a known format split across deltas never shows,
//! and what waited is shown before the step that ends the deltas, the end of the turn
//! included, or its failure.
use crate::support::{git, tempdir};
use orcharness_kernel::engine::{DeltaKind, Engine, EngineError, EngineStep, ToolResult};
use orcharness_kernel::journal::Event;
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::redact::REDACTED;
use orcharness_kernel::{EventSink, Harness, HarnessConfig};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// No known token format: only its file says it is a secret.
const VALUE: &str = "Tr0ub4dor-and-3-horses";
/// A token of a known format, fake.
const TOKEN: &str = "ghp_FAKEfakeFAKEfakeFAKEfakeFAKEfake00";

#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Delta(DeltaKind, String),
    Event(String),
}

/// Every delta and every committed event, in the order the window gets them.
#[derive(Default)]
struct Window(Mutex<Vec<Seen>>);

impl EventSink for Window {
    fn publish(&self, event: &Event) {
        self.0.lock().unwrap().push(Seen::Event(event.kind.clone()));
    }

    fn delta(&self, _: &str, kind: DeltaKind, text: &str) {
        self.0.lock().unwrap().push(Seen::Delta(kind, text.into()));
    }
}

impl Window {
    fn shown(&self, kind: DeltaKind) -> String {
        let seen = self.0.lock().unwrap();
        seen.iter()
            .filter_map(|seen| match seen {
                Seen::Delta(k, text) if *k == kind => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    /// Where the first event of `kind` is, and the last delta.
    fn positions(&self, kind: &str) -> (usize, usize) {
        let seen = self.0.lock().unwrap();
        let event = seen
            .iter()
            .position(|s| *s == Seen::Event(kind.into()))
            .unwrap_or_else(|| panic!("no {kind}"));
        let delta = seen
            .iter()
            .rposition(|s| matches!(s, Seen::Delta(..)))
            .expect("some delta");
        (event, delta)
    }
}

fn repo_with_env(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".env"), format!("DB_PASSWORD={VALUE}\n")).unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

fn open(dir: &Path) -> (Harness, Arc<Window>) {
    let window = Arc::new(Window::default());
    let harness = Harness::open(
        HarnessConfig::new(dir.join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        window.clone(),
    )
    .unwrap();
    (harness, window)
}

/// `text` one character per delta.
fn spelled(kind: DeltaKind, text: &str) -> Vec<EngineStep> {
    text.chars()
        .map(|c| EngineStep::Delta {
            kind,
            text: c.into(),
        })
        .collect()
}

/// What a probe checks just before the first step that is not a delta, or the failure.
type Probe = Box<dyn FnMut() + Send>;

/// Plays its steps, then fails with an engine error when `fails`, else ends the turn.
struct Streaming {
    steps: VecDeque<EngineStep>,
    fails: bool,
    probe: Option<Probe>,
}

impl Streaming {
    fn new(steps: Vec<EngineStep>, fails: bool) -> Self {
        Self {
            steps: steps.into(),
            fails,
            probe: None,
        }
    }

    fn probed(steps: Vec<EngineStep>, fails: bool, probe: Probe) -> Self {
        Self {
            probe: Some(probe),
            ..Self::new(steps, fails)
        }
    }
}

impl Engine for Streaming {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
        Ok(())
    }

    fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if !matches!(self.steps.front(), Some(EngineStep::Delta { .. })) {
            if let Some(mut probe) = self.probe.take() {
                probe();
            }
        }
        match self.steps.pop_front() {
            Some(step) => Ok(step),
            None if self.fails => Err(EngineError("stream broken".into())),
            None => Ok(EngineStep::Done),
        }
    }
}

/// A probe that checks the text the window has so far shows neither `held` nor a mask.
fn still_held(window: &Arc<Window>, kind: DeltaKind, held: &'static str) -> Probe {
    let window = Arc::clone(window);
    Box::new(move || {
        let shown = window.shown(kind);
        assert!(
            !shown.contains(held) && !shown.contains(REDACTED),
            "the tail is still pending: {shown:?}"
        );
    })
}

/// The last delta of `kind`, and where it is.
fn last_delta(window: &Window, kind: DeltaKind) -> (usize, String) {
    let seen = window.0.lock().unwrap();
    seen.iter()
        .enumerate()
        .rev()
        .find_map(|(at, s)| match s {
            Seen::Delta(k, text) if *k == kind => Some((at, text.clone())),
            _ => None,
        })
        .expect("a delta")
}

fn position(window: &Window, kind: &str) -> usize {
    let seen = window.0.lock().unwrap();
    seen.iter()
        .position(|s| *s == Seen::Event(kind.into()))
        .unwrap_or_else(|| panic!("no {kind}"))
}

#[test]
fn a_value_spelled_across_deltas_never_reaches_the_window_and_the_tail_is_flushed() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-1", "HEAD").unwrap();
    let text = format!("Le mot de passe est {VALUE}, et la clé {TOKEN}");
    let reasoning = format!("Je lis {VALUE}");
    let mut steps = spelled(DeltaKind::Reasoning, &reasoning);
    steps.extend(spelled(DeltaKind::Text, &text));
    // The message ends on the value: it waits until the turn ends.
    let mut engine = Streaming::new(steps, false);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();

    assert_eq!(
        window.shown(DeltaKind::Text),
        format!("Le mot de passe est {REDACTED}, et la clé {REDACTED}")
    );
    assert_eq!(
        window.shown(DeltaKind::Reasoning),
        format!("Je lis {REDACTED}")
    );
    let (finished, last_delta) = window.positions("turn.finished");
    assert!(
        last_delta < finished,
        "the tail is shown before the turn ends"
    );
}

/// `=` then `ab` glued to the value: the run `ab…` waits for a character outside a token,
/// so the masked value is still pending when the boundary comes.
#[test]
fn what_waits_is_shown_masked_before_the_message_and_before_a_failure() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-2", "HEAD").unwrap();
    let text = format!("valeur=ab{VALUE}");
    let mut steps = spelled(DeltaKind::Text, &text);
    steps.push(EngineStep::Say { text: text.clone() });
    let probe = still_held(&window, DeltaKind::Text, "ab");
    let mut engine = Streaming::probed(steps, false, probe);
    harness.run_turn(&mut task, "Lis", &mut engine).unwrap();
    assert_eq!(
        window.shown(DeltaKind::Text),
        format!("valeur=ab{REDACTED}")
    );
    let (at, tail) = last_delta(&window, DeltaKind::Text);
    assert!(tail.ends_with(&format!("ab{REDACTED}")), "{tail:?}");
    assert!(
        at < position(&window, "engine.message"),
        "before its message"
    );

    // The next turn starts with nothing waiting, and fails with the value still held.
    window.0.lock().unwrap().clear();
    let probe = still_held(&window, DeltaKind::Text, "ab");
    let steps = spelled(DeltaKind::Text, &format!("encore=ab{VALUE}"));
    let mut engine = Streaming::probed(steps, true, probe);
    assert!(harness.run_turn(&mut task, "Encore", &mut engine).is_err());
    assert_eq!(
        window.shown(DeltaKind::Text),
        format!("encore=ab{REDACTED}")
    );
    let (at, tail) = last_delta(&window, DeltaKind::Text);
    assert!(tail.ends_with(&format!("ab{REDACTED}")), "{tail:?}");
    assert!(at < position(&window, "turn.failed"), "before the failure");
}

/// Known limit, documented, not a promise: an ACP agent emits `Say` when its text message
/// changes while its reasoning goes on. Every step but a delta or a usage report flushes
/// both streams, so a value whose halves are on either side of it in the reasoning is shown
/// as its two halves stood, each unmasked: together, the whole value.
#[test]
fn known_limit_a_message_between_two_halves_of_a_reasoning_value_shows_them() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-5", "HEAD").unwrap();
    let half = VALUE.len() / 2;
    let mut steps = spelled(DeltaKind::Reasoning, &format!("je lis {}", &VALUE[..half]));
    steps.push(EngineStep::Say {
        text: "Je regarde.".into(),
    });
    steps.extend(spelled(
        DeltaKind::Reasoning,
        &format!("{} fin", &VALUE[half..]),
    ));
    harness
        .run_turn(&mut task, "Lis", &mut Streaming::new(steps, false))
        .unwrap();
    assert_eq!(
        window.shown(DeltaKind::Reasoning),
        format!("je lis {VALUE} fin")
    );
}

/// Claude queues its tool call before the `Say` of the text before it: the tail is shown
/// before the tool entry, which settles the text preview in the window.
#[test]
fn a_tool_entry_receives_the_text_tail_before_it() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-6", "HEAD").unwrap();
    let mut steps = spelled(DeltaKind::Text, "Je lance la commande");
    steps.push(EngineStep::Event {
        kind: "claude.tool".into(),
        payload: serde_json::json!({"id": "t1", "name": "Bash", "input": {}}),
    });
    steps.push(EngineStep::Say {
        text: "Je lance la commande".into(),
    });
    let probe = still_held(&window, DeltaKind::Text, "commande");
    harness
        .run_turn(
            &mut task,
            "Lance",
            &mut Streaming::probed(steps, false, probe),
        )
        .unwrap();
    assert_eq!(window.shown(DeltaKind::Text), "Je lance la commande");
    let (at, tail) = last_delta(&window, DeltaKind::Text);
    assert!(tail.ends_with("commande"), "{tail:?}");
    assert!(
        at < position(&window, "engine.claude.tool"),
        "before the tool entry"
    );
}

/// OpenRouter queues a `Usage` and its `<service>.usage` event between two chunks of one
/// answer: a value split there keeps waiting through both.
#[test]
fn a_usage_report_between_two_halves_of_a_value_does_not_release_them() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-4", "HEAD").unwrap();
    let half = VALUE.len() / 2;
    let steps = vec![
        EngineStep::Delta {
            kind: DeltaKind::Text,
            text: format!("valeur {}", &VALUE[..half]),
        },
        EngineStep::Usage(Vec::new()),
        // What OpenRouter queues with each `Usage`.
        EngineStep::Event {
            kind: "openrouter.usage".into(),
            payload: serde_json::json!({"usage": {"totalTokens": 12}}),
        },
        EngineStep::Usage(Vec::new()),
        EngineStep::Delta {
            kind: DeltaKind::Text,
            text: format!("{} fin", &VALUE[half..]),
        },
        EngineStep::Say {
            text: format!("valeur {VALUE} fin"),
        },
    ];
    harness
        .run_turn(&mut task, "Lis", &mut Streaming::new(steps, false))
        .unwrap();
    let shown = window.shown(DeltaKind::Text);
    assert_eq!(shown, format!("valeur {REDACTED} fin"));
    let (message, last_delta) = window.positions("engine.message");
    assert!(last_delta < message);
}

/// Known limit, documented, not a promise: an engine event between two halves of a value
/// (any kind but a `.usage` one) flushes both streams, and each half is shown as it
/// stood: together, the whole value.
#[test]
fn known_limit_an_event_between_two_halves_of_a_value_shows_them() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-7", "HEAD").unwrap();
    let half = VALUE.len() / 2;
    let steps = vec![
        EngineStep::Delta {
            kind: DeltaKind::Text,
            text: format!("valeur {}", &VALUE[..half]),
        },
        EngineStep::Usage(Vec::new()),
        EngineStep::Event {
            kind: "openrouter.trace".into(),
            payload: serde_json::json!({"note": "metadata"}),
        },
        EngineStep::Delta {
            kind: DeltaKind::Text,
            text: format!("{} fin", &VALUE[half..]),
        },
    ];
    harness
        .run_turn(&mut task, "Lis", &mut Streaming::new(steps, false))
        .unwrap();
    assert_eq!(window.shown(DeltaKind::Text), format!("valeur {VALUE} fin"));
}

/// Without a secret, the window gets the very bytes the engine wrote.
#[test]
fn deltas_without_a_secret_are_shown_as_written() {
    let dir = tempdir();
    let repo = repo_with_env(dir.path());
    let (harness, window) = open(dir.path());
    let mut task = harness.create_task(&repo, "deltas-3", "HEAD").unwrap();
    let text = "Voici : `cargo test` passe, sk-learn et Bearer court. Fin";
    let pieces = [
        "Voici : `car",
        "go test` pa",
        "sse, sk-le",
        "arn et Bea",
        "rer court. Fin",
    ];
    let steps = pieces
        .iter()
        .map(|p| EngineStep::Delta {
            kind: DeltaKind::Text,
            text: (*p).into(),
        })
        .collect();
    let mut engine = Streaming::new(steps, false);
    harness.run_turn(&mut task, "Dis", &mut engine).unwrap();
    assert_eq!(window.shown(DeltaKind::Text), text);
}
