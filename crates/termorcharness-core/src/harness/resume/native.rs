//! The engine's own session of a task, for an engine that loads one back
//! ([`Engine::loads_sessions`]: an ACP agent declaring `loadSession`, Claude Code with its
//! sessions kept): journaled as `engine.<id>.session` when the session is opened or loaded,
//! whatever the turn that follows does, and read back when the task reopens or its engine
//! starts again. The files the engine keeps of it go with the task.
use super::super::{Harness, HarnessError};
use crate::engine::Engine;
use serde_json::json;
use std::path::PathBuf;
use termorcharness_store::journal::Event;

/// The session a task last ran in on one engine, as the journal names it.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeSession {
    pub id: String,
    /// The most its usage said that session cost (`sessionUsd` of an ACP agent,
    /// `sessionCostUsd` of Claude Code, in `engine.<id>.usage`).
    pub cost: Option<f64>,
    /// The notes its instructions were built with ([`Engine::session_notes`]), journaled
    /// with it by an engine that reads its instructions again at each start.
    pub notes: Option<String>,
}

/// The session of `engine` the journal says the task last ran in (its last
/// `engine.<id>.session`). None once the task changed engine after it (the turns run
/// elsewhere are not in that session, the recap has them), or once a checkpoint was
/// restored (the session holds turns whose files are gone, the recap says the folder
/// went back).
pub fn native_session(events: &[Event], engine: &str) -> Option<NativeSession> {
    let (opened, usage) = (
        format!("engine.{engine}.session"),
        format!("engine.{engine}.usage"),
    );
    let mut found: Option<NativeSession> = None;
    for event in events {
        if event.kind == "task.engine_changed" || event.kind == "checkpoint.restored" {
            found = None;
        } else if event.kind == opened {
            if let Some(id) = event.payload["sessionId"].as_str() {
                if found.as_ref().is_none_or(|known| known.id != id) {
                    found = Some(NativeSession {
                        id: id.to_owned(),
                        cost: None,
                        notes: event.payload["notes"].as_str().map(str::to_owned),
                    });
                }
            }
        } else if event.kind == usage {
            let payload = &event.payload;
            let usd = payload["sessionUsd"]
                .as_f64()
                .or_else(|| payload["sessionCostUsd"].as_f64());
            if let (Some(session), Some(usd)) = (found.as_mut(), usd) {
                session.cost = Some(session.cost.map_or(usd, |known| known.max(usd)));
            }
        }
    }
    found
}

impl Harness {
    /// Journals the session `engine` has open (`engine.<id>.session`) when the journal does
    /// not already name it the task's: called once it is opened ahead, loaded, or at the
    /// start of a turn, before anything of that turn can fail. With it, the notes of its
    /// instructions and the folders where the engine keeps its files
    /// ([`Engine::runtime_cache_paths`]), removed with the task.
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
        if native_session(&events, engine.id()).is_some_and(|known| known.id == session) {
            return Ok(());
        }
        let mut payload = json!({ "sessionId": session });
        if let Some(notes) = engine.session_notes() {
            payload["notes"] = json!(notes);
        }
        let caches = engine.runtime_cache_paths();
        if !caches.is_empty() {
            payload["caches"] = json!(caches);
        }
        self.record_engine_fact(task_id, engine.id(), "session", payload)
    }

    /// Removes what the engines kept of every session the task journaled with its folders
    /// (`caches` of `engine.<id>.session`): only that session's own files, under a root
    /// termorcharness controls ([`super::super::runtime::delete_session_files`]).
    pub(in crate::harness) fn delete_native_sessions(
        &self,
        task_id: &str,
        events: &[Event],
    ) -> Result<(), HarnessError> {
        let sessions = events
            .iter()
            .filter(|e| e.kind.starts_with("engine.") && e.kind.ends_with(".session"));
        for event in sessions {
            let Some(session) = event.payload["sessionId"].as_str() else {
                continue;
            };
            let caches = event.payload["caches"].as_array().into_iter().flatten();
            for path in caches.filter_map(|p| p.as_str()) {
                super::super::runtime::delete_session_files(
                    &self.config.data_dir,
                    task_id,
                    PathBuf::from(path),
                    session.to_owned(),
                )?;
            }
        }
        Ok(())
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
        let session = |events: &[Event]| {
            native_session(events, "opencode").map(|found| (found.id, found.cost))
        };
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

    /// Claude Code's session: its notes come with it, and its running total
    /// (`sessionCostUsd` of `engine.claude.usage`) is where a loaded one counts from.
    #[test]
    fn a_claude_session_keeps_its_notes_and_its_running_total() {
        let events = [
            event(
                "engine.claude.session",
                json!({ "sessionId": "A", "notes": "N" }),
            ),
            event("engine.claude.usage", json!({ "sessionCostUsd": 0.01 })),
            event("engine.claude.usage", json!({ "sessionCostUsd": 0.02 })),
        ];
        assert_eq!(
            native_session(&events, "claude"),
            Some(NativeSession {
                id: "A".into(),
                cost: Some(0.02),
                notes: Some("N".into()),
            })
        );
    }
}
