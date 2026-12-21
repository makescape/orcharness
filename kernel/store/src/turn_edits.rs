//! Effective conversation history after checkpoint-backed turn edits.

use crate::journal::Event;
use std::collections::BTreeSet;

/// Effective revert and redo state reconstructed from a task's journal.
#[derive(Default)]
pub struct TurnEdits {
    reverted: BTreeSet<u32>,
    redo: Vec<(u32, String)>,
    last_edit: i64,
}

impl TurnEdits {
    /// Replays turn edit records to recover which turns are currently reverted.
    pub fn read(events: &[Event]) -> Self {
        let mut edits = Self::default();
        for event in events {
            if matches!(
                event.kind.as_str(),
                "turn.started" | "turn.queued_by_user" | "turn.redo_expired"
            ) {
                edits.redo.clear();
            }
            if let Some((turn, reverted)) = change(event) {
                edits.last_edit = event.seq;
                if reverted {
                    edits.reverted.insert(turn);
                    if let Some(backup) = event.payload["backup"].as_str() {
                        edits.redo.push((turn, backup.to_owned()));
                    }
                } else {
                    edits.reverted.remove(&turn);
                    edits.redo.pop();
                }
            }
        }
        edits
    }

    /// Next reverted turn eligible for redo and its saved checkpoint reference.
    pub fn redo(&self) -> Option<(u32, &str)> {
        self.redo
            .last()
            .map(|(turn, backup)| (*turn, backup.as_str()))
    }

    /// Whether the turn has been reverted and has not since been redone.
    pub fn is_reverted(&self, turn: u32) -> bool {
        self.reverted.contains(&turn)
    }

    /// A summary can contain a reverted turn even if the summary has no turn of its own.
    pub fn keeps(&self, event: &Event) -> bool {
        !event.turn.is_some_and(|turn| self.is_reverted(turn))
            && (!matches!(
                event.kind.as_str(),
                "runtime.compacted" | "runtime.compaction_started" | "runtime.compaction_requested"
            ) || event.seq > self.last_edit)
    }
}

/// The file restore and the corresponding conversation edit commit as one journal event.
pub fn change(event: &Event) -> Option<(u32, bool)> {
    if event.kind != "checkpoint.restored" {
        return None;
    }
    let edit = &event.payload["turnEdit"];
    Some((
        u32::try_from(edit["turn"].as_u64()?).ok()?,
        edit["reverted"].as_bool()?,
    ))
}
