//! The engine's own session of a task, for an engine that loads one back
//! ([`Engine::loads_sessions`], an ACP agent declaring `loadSession`): journaled as
//! `engine.<id>.session` when the session is opened or loaded, whatever the turn that
//! follows does, and read back when the task reopens.
use super::super::{Harness, HarnessError};
use crate::engine::Engine;
use serde_json::json;
use termorcharness_store::journal::Event;

/// The session of `engine` the journal says the task last ran in (its last
/// `engine.<id>.session`), with the most its usage said that session cost (`sessionUsd`
/// of `engine.<id>.usage`). None once the task changed engine after it (the turns run
/// elsewhere are not in that session, the recap has them), or once a checkpoint was
/// restored (the session holds turns whose files are gone, the recap says the folder
/// went back).
pub fn native_session(events: &[Event], engine: &str) -> Option<(String, Option<f64>)> {
    let (opened, usage) = (
        format!("engine.{engine}.session"),
        format!("engine.{engine}.usage"),
    );
    let mut found: Option<(String, Option<f64>)> = None;
    for event in events {
        if event.kind == "task.engine_changed" || event.kind == "checkpoint.restored" {
            found = None;
        } else if event.kind == opened {
            if let Some(id) = event.payload["sessionId"].as_str() {
                if found.as_ref().is_none_or(|(known, _)| known != id) {
                    found = Some((id.to_owned(), None));
                }
            }
        } else if event.kind == usage {
            if let (Some((_, cost)), Some(usd)) =
                (found.as_mut(), event.payload["sessionUsd"].as_f64())
            {
                *cost = Some(cost.map_or(usd, |known| known.max(usd)));
            }
        }
    }
    found
}

impl Harness {
    /// Journals the session `engine` has open (`engine.<id>.session`) when the journal does
    /// not already name it the task's: called once it is opened ahead, loaded, or at the
    /// start of a turn, before anything of that turn can fail.
    pub fn record_engine_session(
        &self,
        task_id: &str,
        engine: &dyn Engine,
    ) -> Result<(), HarnessError> {
        if !engine.loads_sessions() {
            return Ok(());
        }
        let Some(session) = engine.runtime_session() else {
            return Ok(());
        };
        let events = self.journal.task_events(task_id)?;
        if native_session(&events, engine.id()).is_some_and(|(known, _)| known == session) {
            return Ok(());
        }
        self.record_engine_fact(
            task_id,
            engine.id(),
            "session",
            json!({ "sessionId": session }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn event(kind: &str, payload: Value) -> Event {
        Event {
            seq: 0,
            ts_ms: 0,
            task_id: "t".into(),
            turn: None,
            kind: kind.into(),
            payload,
        }
    }

    /// The session a reopened task loads back: the last one its engine opened, with the most
    /// its usage said it cost; none once another engine ran or a checkpoint was restored.
    #[test]
    fn a_reopened_task_loads_the_last_session_its_engine_opened() {
        let opened = |id: &str| event("engine.opencode.session", json!({ "sessionId": id }));
        let usage = |usd: f64| event("engine.opencode.usage", json!({ "sessionUsd": usd }));
        let session = |events: &[Event]| native_session(events, "opencode");
        assert_eq!(session(&[]), None);
        assert_eq!(session(&[opened("A")]), Some(("A".into(), None)));
        // Only `session` names it: an `init` left for display is not the source.
        let init = event("engine.opencode.init", json!({ "sessionId": "Z" }));
        assert_eq!(session(&[opened("A"), init]), Some(("A".into(), None)));
        assert_eq!(
            session(&[
                opened("A"),
                usage(0.5),
                usage(0.25),
                opened("A"),
                usage(0.4)
            ]),
            Some(("A".into(), Some(0.5)))
        );
        assert_eq!(
            session(&[opened("A"), usage(3.0), opened("B"), usage(0.5)]),
            Some(("B".into(), Some(0.5)))
        );
        let changed = event("task.engine_changed", json!({}));
        assert_eq!(session(&[opened("A"), changed.clone()]), None);
        assert_eq!(
            session(&[opened("A"), changed, opened("C")]),
            Some(("C".into(), None))
        );
        let restored = event("checkpoint.restored", json!({ "turn": 1 }));
        assert_eq!(session(&[opened("A"), usage(1.0), restored.clone()]), None);
        assert_eq!(
            session(&[opened("A"), restored, opened("D")]),
            Some(("D".into(), None))
        );
        assert_eq!(native_session(&[opened("A")], "codex"), None);
    }
}
