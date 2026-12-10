//! A turn's live deltas, masked as streams before [`EventSink::delta`] shows them
//! ([`DeltaMasker`]). One per call of `drive`: nothing waits from one turn, or one
//! task, to the next. What waits goes, masked, before every step but a delta, a usage
//! report or its usage event ([`LiveDeltas::before`]), at the end of the turn, and when `drive` leaves early
//! on an error (`Drop`).
//!
//! [`EventSink::delta`]: crate::harness::EventSink::delta
use crate::engine::{DeltaKind, EngineStep};
use crate::harness::{Harness, HarnessError};
use crate::secret_values::deltas::{DeltaMasker, SystemClock};

pub(super) struct LiveDeltas<'a> {
    harness: &'a Harness,
    task_id: String,
    masker: DeltaMasker,
}

/// Whether what waits keeps waiting through `step`: only through a delta, a usage report
/// and the usage event that comes with it. OpenRouter queues `Usage` and its
/// `<service>.usage` event between two chunks of one answer; a usage figure makes no entry
/// that settles a preview (`a_usage_event_makes_no_entry_that_settles_a_preview`, against
/// the projection). Before any other step both streams are flushed, so the window has the
/// whole preview before whatever entry that step becomes: nothing else has to be kept in
/// step with the projection or with what the window settles.
fn holds(step: &Result<EngineStep, HarnessError>) -> bool {
    match step {
        Ok(EngineStep::Delta { .. } | EngineStep::Usage(_)) => true,
        Ok(EngineStep::Event { kind, .. }) => kind.ends_with(".usage"),
        _ => false,
    }
}

impl<'a> LiveDeltas<'a> {
    pub(super) fn new(harness: &'a Harness, task_id: &str) -> Self {
        Self {
            harness,
            task_id: task_id.to_owned(),
            masker: DeltaMasker::default(),
        }
    }

    /// Masked against the values the journal would use for this task now: a cell of
    /// this turn that wrote a secret file adds its values from the next delta on. An
    /// empty delta (OpenCode's heartbeat on a quiet turn, which the window counts as
    /// activity) is passed on as it is, the buffers untouched.
    pub(super) fn push(&mut self, kind: DeltaKind, text: &str) {
        if text.is_empty() {
            self.harness.sink.delta(&self.task_id, kind, text);
            return;
        }
        let values = self.harness.secret_values(&self.task_id);
        let ready = self
            .masker
            .push(values.as_deref(), kind, text, &SystemClock);
        if !ready.is_empty() {
            self.harness.sink.delta(&self.task_id, kind, &ready);
        }
    }

    /// Before `step` is handled: unless it holds, what waits goes.
    pub(super) fn before(&mut self, step: &Result<EngineStep, HarnessError>) {
        if !holds(step) {
            self.flush();
        }
    }

    /// What waits in both streams, masked.
    pub(super) fn flush(&mut self) {
        if self.masker.is_empty() {
            return;
        }
        let values = self.harness.secret_values(&self.task_id);
        for (kind, text) in self.masker.finish(values.as_deref(), &SystemClock) {
            self.harness.sink.delta(&self.task_id, kind, &text);
        }
    }
}

impl Drop for LiveDeltas<'_> {
    /// `drive` left on an error: what waited is shown masked, never dropped unsaid. Not
    /// while a panic unwinds: a sink that panicked would panic again here and abort the
    /// process, where the panic alone leaves the task failed and the host alive.
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::{EventSink, HarnessConfig};
    use crate::permissions::{Decision, StaticApprover};
    use crate::secret_values::SecretValues;
    use orcharness_kernel_store::journal::Event;
    use orcharness_kernel_store::redact::REDACTED;
    use std::sync::{Arc, Mutex};

    const VALUE: &str = "Zx9-s3cr3t-Value-0123";

    #[derive(Default)]
    struct Window(Mutex<Vec<String>>);

    impl EventSink for Window {
        fn publish(&self, event: &Event) {
            self.0.lock().unwrap().push(format!("event {}", event.kind));
        }

        fn delta(&self, _: &str, _: DeltaKind, text: &str) {
            self.0.lock().unwrap().push(text.to_owned());
        }
    }

    fn open(dir: &std::path::Path) -> (Harness, Arc<Window>) {
        let window = Arc::new(Window::default());
        let harness = Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            window.clone(),
        )
        .unwrap();
        (harness, window)
    }

    /// What `holds` relies on for a `<engine>.usage` event: journaled as
    /// `engine.<engine>.usage`, the projection makes no assistant entry of it, and only
    /// an assistant entry settles a preview in the window.
    #[test]
    fn a_usage_event_makes_no_entry_that_settles_a_preview() {
        use orcharness_kernel_store::transcript::{project, Role};
        for engine in ["claude", "codex", "opencode", "openrouter", "some-agent"] {
            let event = Event {
                seq: 1,
                ts_ms: 0,
                task_id: "t".into(),
                turn: Some(1),
                kind: format!("engine.{engine}.usage"),
                payload: serde_json::json!({
                    "measured": true,
                    "usage": {"totalTokens": 12, "inputTokens": 10},
                }),
            };
            let entries = project(&[event]);
            assert!(
                entries.iter().all(|entry| entry.role != Role::Assistant),
                "{engine}: {entries:?}"
            );
        }
    }

    #[test]
    fn only_deltas_and_usage_reports_hold() {
        let event = |kind: &str| {
            Ok(EngineStep::Event {
                kind: kind.into(),
                payload: serde_json::Value::Null,
            })
        };
        assert!(holds(&Ok(EngineStep::Usage(Vec::new()))));
        let delta = EngineStep::Delta {
            kind: DeltaKind::Text,
            text: "x".into(),
        };
        assert!(holds(&Ok(delta)));
        assert!(holds(&event("openrouter.usage")));
        assert!(holds(&event("codex.usage")));
        for step in [
            event("openrouter.usage_notice"),
            event("usage"),
            event("opencode.native_tool"),
            event("someday.new"),
            Ok(EngineStep::Say { text: "x".into() }),
            Ok(EngineStep::Done),
            Err(HarnessError::Stopped("stop".into())),
        ] {
            assert!(!holds(&step), "{step:?}");
        }
    }

    /// An empty delta reaches the window as it is, and leaves what waits waiting.
    #[test]
    fn an_empty_heartbeat_is_passed_on_as_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let (harness, window) = open(dir.path());
        let mut deltas = LiveDeltas::new(&harness, "t1");
        deltas.push(DeltaKind::Text, "a word");
        deltas.push(DeltaKind::Text, "");
        deltas.push(DeltaKind::Reasoning, "");
        assert_eq!(*window.0.lock().unwrap(), ["a ", "", ""]);
        deltas.flush();
        assert_eq!(*window.0.lock().unwrap(), ["a ", "", "", "word"]);
    }

    /// The `Drop` path: a function that leaves by `?` while a value waits shows it masked
    /// before its caller goes on, as `run_admitted_turn` journals `turn.failed` after
    /// `drive` returned.
    #[test]
    fn leaving_early_shows_what_waited_masked() {
        let dir = tempfile::tempdir().unwrap();
        let (harness, window) = open(dir.path());
        let values = SecretValues::new(&[(".env".into(), vec![VALUE.into()])]);
        harness.use_secret_values("t1", Arc::new(values));
        // `=` then `ab` glued to the value: the run `ab…` waits for a character outside a
        // token, so the masked value is still pending when the function leaves.
        let drive = || -> Result<(), HarnessError> {
            let mut deltas = LiveDeltas::new(&harness, "t1");
            for c in format!("the key=ab{VALUE}").chars() {
                deltas.push(DeltaKind::Text, &c.to_string());
            }
            let before = window.0.lock().unwrap().concat();
            assert!(
                !before.contains("ab") && !before.contains(REDACTED),
                "{before}"
            );
            Err(HarnessError::Stopped("journal".into()))?;
            unreachable!()
        };
        assert!(drive().is_err());
        window.0.lock().unwrap().push("turn.failed".into());
        let seen = window.0.lock().unwrap().clone();
        assert_eq!(seen.concat(), format!("the key=ab{REDACTED}turn.failed"));
        assert!(!seen.concat().contains(&VALUE[..4]));
    }
}
