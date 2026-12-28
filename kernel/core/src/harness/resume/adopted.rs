//! A task that goes on in a conversation of its engine's own CLI (`nativeImport` of
//! `harness_start`): what it keeps of it, and which session its engine loads.
//!
//! The harness keeps the conversation as it was checked, in `native-imports/<task>/`, for as
//! long as the task lives. The engine opens a session of its own from that copy, journaled
//! as any (`engine.<id>.session`), and loads it back afterwards. When that session no longer
//! holds (its turns were taken back, it saw a secret), another one starts from the same copy,
//! with the recap of the task's own turns. The conversation itself is never replaced by a
//! summary: an engine that cannot go on in it is an error.
use super::super::{Harness, HarnessError};
use super::native::{native_session, NativeSession};
use orcharness_kernel_store::journal::Event;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write;
use std::path::PathBuf;

/// Folder of the copies, in the data directory.
const COPIES: &str = "native-imports";
/// `task.adopted`: the task took its conversation in.
const ADOPTED: &str = "task.adopted";

/// The conversation a task goes on in.
#[derive(Debug, Clone, PartialEq)]
pub struct Adopted {
    /// The engine it was held with, the only one that can read it.
    pub engine: String,
    /// Its id in that engine's CLI.
    pub external_id: String,
    /// The harness's copy of it.
    pub copy: PathBuf,
    /// The digest of the account it belongs to.
    pub account: String,
    /// What it had cost when it was taken in, in US dollars: not the task's spending.
    pub cost_usd: Option<f64>,
}

/// The session the task's engine goes on in, when it ran in one that still holds. `None`: it
/// starts one from the copy. Unlike [`native_session`]:
///
/// - a session its engine never answered in does not count: Claude Code keeps nothing of it;
/// - a change of mode does not end it: a recap would lose the conversation. Its instructions
///   are given again, for the mode of now.
pub fn adopted_session(events: &[Event], engine: &str) -> Option<NativeSession> {
    let kept: Vec<Event> = events
        .iter()
        .filter(|event| event.kind != "task.mode_changed")
        .cloned()
        .collect();
    let answered = format!("engine.{engine}.init");
    native_session(&kept, engine).filter(|session| {
        kept.iter()
            .any(|e| e.kind == answered && e.payload["sessionId"] == session.id.as_str())
    })
}

impl Harness {
    /// Keeps the conversation `task_id` was admitted to go on in
    /// ([`orcharness_kernel_store::journal::Journal::adopt_import`]), as its checked `bytes`.
    pub fn keep_adopted(&self, task_id: &str, bytes: &[u8]) -> Result<(), HarnessError> {
        let import = self
            .journal
            .import_of(task_id)?
            .ok_or_else(|| HarnessError::Reopen("no imported conversation is its own".into()))?;
        let folder = self.adopted_folder(task_id);
        orcharness_kernel_platform::private_dir(&folder)?;
        let copy = folder.join(format!("{}.jsonl", import.external_id));
        let mut options = std::fs::OpenOptions::new();
        let mut file =
            orcharness_kernel_platform::private_file(options.write(true).create_new(true))
                .open(copy)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        let payload = json!({
            "provider": import.provider, "externalId": import.external_id,
            "origin": import.detail["origin"], "revision": import.detail["revision"],
            "bytes": bytes.len(),
        });
        self.record(task_id, None, ADOPTED, payload).map(drop)
    }

    /// The conversation the task goes on in; `None` for any other task, and for one whose
    /// user asked for a fresh context since. An error when it was to go on in one and cannot:
    /// it never goes on without it.
    pub fn adopted_conversation(&self, task_id: &str) -> Result<Option<Adopted>, HarnessError> {
        let Some(import) = self.journal.import_of(task_id)? else {
            return Ok(None);
        };
        let events = self.journal.task_events(task_id)?;
        if events.iter().any(crate::harness::fresh::boundary) {
            return Ok(None);
        }
        let lost = |why: &str| HarnessError::Reopen(format!("{why}. Nothing was sent"));
        if !import.held {
            return Err(lost(
                "another session goes on in its imported conversation since",
            ));
        }
        let copy = self
            .adopted_folder(task_id)
            .join(format!("{}.jsonl", import.external_id));
        let revision = import.detail["revision"].as_str().unwrap_or_default();
        let whole = std::fs::read(&copy)
            .is_ok_and(|bytes| format!("{:x}", Sha256::digest(&bytes)) == revision);
        if !whole {
            return Err(lost(
                "its imported conversation was not taken in whole: import it in a new session",
            ));
        }
        Ok(Some(Adopted {
            engine: import.provider,
            external_id: import.external_id,
            copy,
            account: import.detail["account"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            cost_usd: import.detail["costUsd"].as_f64(),
        }))
    }

    pub(in crate::harness) fn adopted_folder(&self, task_id: &str) -> PathBuf {
        self.config.data_dir.join(COPIES).join(task_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::harness::resume::tests::event;
    use serde_json::Value;

    fn opened(id: &str) -> Event {
        event(
            0,
            None,
            "engine.claude.session",
            json!({ "sessionId": id, "sessionUsd": 5.0 }),
        )
    }

    fn answered(id: &str) -> Event {
        event(0, Some(1), "engine.claude.init", json!({ "sessionId": id }))
    }

    fn said(kind: &str, payload: Value) -> Event {
        event(0, None, kind, payload)
    }

    #[test]
    fn a_session_counts_once_its_engine_answered_in_it() {
        let session = |events: &[Event]| adopted_session(events, "claude").map(|s| s.id);
        assert_eq!(
            session(&[opened("A")]),
            None,
            "cut before its first message"
        );
        assert_eq!(session(&[opened("A"), answered("A")]), Some("A".into()));
        assert_eq!(session(&[opened("A"), answered("A"), opened("B")]), None);
        let kept = adopted_session(&[opened("A"), answered("A")], "claude").unwrap();
        assert_eq!(kept.cost, Some(5.0));
    }

    #[test]
    fn a_change_of_mode_keeps_it_and_a_turn_taken_back_does_not() {
        let mode = said("task.mode_changed", json!({}));
        let restored = said("checkpoint.restored", json!({ "turn": 1 }));
        let tainted = said("task.tainted", json!({}));
        let ran = [opened("A"), answered("A")];
        let after = |last: Event| {
            let events: Vec<Event> = ran.iter().cloned().chain([last]).collect();
            adopted_session(&events, "claude").map(|s| s.id)
        };
        assert_eq!(after(mode), Some("A".into()));
        assert_eq!(after(restored), None);
        assert_eq!(after(tainted), None);
    }
}
