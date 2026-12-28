//! The engine's own session of a task, for an engine that loads one back
//! ([`Engine::loads_sessions`]: an ACP agent declaring `loadSession`, Claude Code with its
//! sessions kept): journaled as `engine.<id>.session` when the session is opened or loaded,
//! whatever the turn that follows does, and read back when the task reopens or its engine
//! starts again. The files the engine keeps of it go with the task.
use super::super::{Harness, HarnessError};
use crate::engine::Engine;
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub type NativeSessionCleanup = fn(&Path, &str, &BTreeSet<&str>) -> Result<(), String>;

/// The session a task last ran in on one engine, as the journal names it.
#[derive(Debug, Clone, PartialEq)]
pub struct NativeSession {
    /// Provider session ID needed to resume the conversation.
    pub id: String,
    /// The most its usage said that session cost (`sessionUsd` of an ACP agent,
    /// `sessionCostUsd` of Claude Code, in `engine.<id>.usage`).
    pub cost: Option<f64>,
    /// The notes its instructions were built with ([`Engine::session_notes`]), journaled
    /// with it by an engine that reads its instructions again at each start.
    pub notes: Option<String>,
}

/// What ends every native session the task had before it: the folder went back
/// (`checkpoint.restored`) or moved (`task.rebased`), so those sessions hold turns whose files
/// are gone; the permission mode changed (`task.mode_changed`), so their instructions name
/// another mode; the task changed engine or account (`task.engine_changed`), so the turns
/// run elsewhere are not in them. The recap has all of it.
const ENDS_SESSIONS: &[&str] = &[
    "checkpoint.restored",
    "runtime.compacted",
    "task.rebased",
    "task.mode_changed",
    "task.engine_changed",
];

/// A task none of whose sessions is ever loaded again: it saw a secret (`task.tainted`), or
/// one of its messages held a value the journal masks (`secretInMessage` of
/// `turn.started`). The engine's transcript keeps such values unmasked; the recap does not.
pub fn native_resume_barred(events: &[Event]) -> bool {
    events.iter().any(|e| {
        e.kind == "task.tainted"
            || (e.kind == "turn.started" && e.payload["secretInMessage"] == true)
    })
}

/// The session of `engine` the journal says the task last ran in (its last
/// `engine.<id>.session`), with its cost baseline: the `sessionUsd` journaled with it, and
/// the most its usage said since. None when the task may not resume natively
/// ([`native_resume_barred`]), or once something ended its sessions ([`ENDS_SESSIONS`]):
/// a session journaled before that never counts again, even journaled anew after it.
pub fn native_session(events: &[Event], engine: &str) -> Option<NativeSession> {
    if native_resume_barred(events)
        || crate::harness::checkpoints::pending_restore(events).is_some()
    {
        return None;
    }
    let (opened, usage) = (
        format!("engine.{engine}.session"),
        format!("engine.{engine}.usage"),
    );
    let mut found: Option<NativeSession> = None;
    let (mut seen, mut ended) = (Vec::<String>::new(), Vec::<String>::new());
    for event in events {
        if ENDS_SESSIONS.contains(&event.kind.as_str()) || crate::harness::fresh::boundary(event) {
            found = None;
            ended.append(&mut seen);
        } else if event.kind == opened {
            let Some(id) = event.payload["sessionId"].as_str() else {
                continue;
            };
            if ended.iter().any(|old| old == id) {
                continue;
            }
            seen.push(id.to_owned());
            if found.as_ref().is_none_or(|known| known.id != id) {
                found = Some(NativeSession {
                    id: id.to_owned(),
                    cost: None,
                    notes: event.payload["notes"].as_str().map(str::to_owned),
                });
            }
            if let (Some(session), Some(usd)) =
                (found.as_mut(), event.payload["sessionUsd"].as_f64())
            {
                session.cost = Some(session.cost.map_or(usd, |known| known.max(usd)));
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
        // Once per session id: one journaled before a restore never comes back after it.
        let kind = format!("engine.{}.session", engine.id());
        if self
            .journal
            .task_kinds(&[task_id], &[&kind])?
            .iter()
            .any(|e| e.payload["sessionId"] == session.as_str())
        {
            return Ok(());
        }
        let mut payload = json!({ "sessionId": session });
        if let Some(identity) = engine.native_session_identity() {
            payload["accountBinding"] = json!(identity);
        }
        // Its cost baseline, so that a resume finds it even before its next usage.
        if let Some(usd) = engine.session_cost() {
            payload["sessionUsd"] = json!(usd);
        }
        if let Some(notes) = engine.session_notes() {
            payload["notes"] = json!(notes);
        }
        let caches = engine.runtime_cache_paths();
        if !caches.is_empty() {
            payload["caches"] = json!(caches);
        }
        self.record_engine_fact(task_id, engine.id(), "session", payload)
    }

    /// A task that may not resume natively ([`native_resume_barred`]) leaves nothing of its
    /// sessions behind once closed: its transcripts go at once, not with the task. Called at
    /// its close, and again when it reopens, for an app that quit before its close ended.
    pub fn forget_barred_sessions(&self, task_id: &str) -> Result<(), HarnessError> {
        let events = self.journal.task_events(task_id)?;
        if native_resume_barred(&events) {
            self.delete_native_sessions(task_id, &events)?;
        }
        Ok(())
    }

    /// Removes what the engines kept of every session the task journaled with its folders
    /// (`caches` of `engine.<id>.session`): only that session's own files, under a root
    /// orcharness controls ([`super::super::runtime::delete_session_files`]).
    pub(in crate::harness) fn delete_native_sessions(
        &self,
        task_id: &str,
        events: &[Event],
    ) -> Result<(), HarnessError> {
        let mut stored = BTreeMap::<&str, BTreeSet<&str>>::new();
        let cleanup = self
            .config
            .native_session_cleanup
            .filter(|_| native_resume_barred(events));
        let sessions = events.iter().filter_map(|event| {
            let engine = event
                .kind
                .strip_prefix("engine.")?
                .strip_suffix(".session")?;
            Some((engine, event))
        });
        for (engine, event) in sessions {
            let Some(session) = event.payload["sessionId"].as_str() else {
                continue;
            };
            if cleanup.is_some() {
                stored.entry(engine).or_default().insert(session);
            }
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
        if let Some(cleanup) = cleanup {
            for (engine, ids) in stored {
                cleanup(&self.config.data_dir, engine, &ids)
                    .map_err(|error| std::io::Error::other(format!("{engine}: {error}")))?;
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

    #[test]
    fn fresh_context_rejects_repeated_old_session_ids_and_preserves_task_taint() {
        let open = |id: &str| event("engine.claude.session", json!({"sessionId":id}));
        let mut events = vec![
            open("old"),
            event("turn.queued_by_user", json!({"freshContext":true})),
            open("old"),
        ];
        assert!(native_session(&events, "claude").is_none());
        events.push(open("new"));
        events.push(open("old"));
        assert_eq!(native_session(&events, "claude").unwrap().id, "new");
        events.insert(0, event("task.tainted", json!({})));
        assert!(native_session(&events, "claude").is_none());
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

    /// A restore, a rebase or a mode change ends the sessions before it: one of them journaled
    /// again after it (the engine kept running) is never the one a task loads back.
    #[test]
    fn a_session_from_before_a_restore_never_counts_again() {
        let opened = |id: &str| event("engine.claude.session", json!({ "sessionId": id }));
        for kind in ["checkpoint.restored", "task.rebased", "task.mode_changed"] {
            let ended = event(kind, json!({}));
            let session = |events: &[Event]| native_session(events, "claude").map(|s| s.id);
            assert_eq!(
                session(&[opened("A"), ended.clone(), opened("A")]),
                None,
                "{kind}"
            );
            assert_eq!(
                session(&[opened("A"), ended.clone(), opened("A"), opened("B")]),
                Some("B".into()),
                "{kind}"
            );
        }
    }

    /// A task that saw a secret, or whose message held a masked value, never loads a session.
    #[test]
    fn a_task_with_a_secret_never_resumes_natively() {
        let opened = event("engine.claude.session", json!({ "sessionId": "A" }));
        let tainted = event("task.tainted", json!({ "source": {} }));
        let masked = event("turn.started", json!({ "secretInMessage": true }));
        let clean = event("turn.started", json!({ "consigne": "x" }));
        assert!(native_session(&[clean.clone(), opened.clone()], "claude").is_some());
        assert_eq!(native_session(&[opened.clone(), tainted], "claude"), None);
        assert_eq!(native_session(&[masked, opened], "claude"), None);
    }

    /// The cost journaled with the session id is its baseline before any usage of it.
    #[test]
    fn the_cost_journaled_with_a_session_is_its_baseline() {
        let opened = event(
            "engine.claude.session",
            json!({ "sessionId": "A", "sessionUsd": 0.5 }),
        );
        assert_eq!(native_session(&[opened], "claude").unwrap().cost, Some(0.5));
    }
}
