//! Where a task's changes count from, read from its journal. `task.created`
//! names the project's commit the task started from; a rebase (`task.rebased`)
//! moves it to the project's commit then, and a restore (`checkpoint.restored`)
//! journals `base` when going back to a checkpoint made on another base. Every
//! reader of a task's base (changes view, apply, fork, reopen, workers) goes
//! through [`Bases`]: a journal without a rebase gives `task.created.base`.

use orcharness_kernel_store::journal::Event;
use serde_json::Value;
use std::collections::HashMap;

/// A rebase laid out with its conflicts: until a checkpoint without its
/// markers exists, apply (and publish) refuse.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflicted {
    /// The checkpoint the conflicted tree was laid out as.
    pub commit: String,
    /// The project's commit and the task's folder that were merged: their
    /// markers (`<<<<<<< <ours>`, `>>>>>>> <theirs>`) are this rebase's.
    pub ours: String,
    /// Task-side label used in the conflict markers.
    pub theirs: String,
    /// Repository-relative paths with unresolved conflicts.
    pub paths: Vec<String>,
}

impl Conflicted {
    /// Returns the opening and closing conflict markers that identify this merge.
    pub fn markers(&self) -> Vec<String> {
        vec![
            format!("<<<<<<< {}", self.ours),
            format!(">>>>>>> {}", self.theirs),
        ]
    }

    fn from(payload: &Value) -> Option<Self> {
        if payload["conflicted"] != true {
            return None;
        }
        let text = |key: &str| payload[key].as_str().unwrap_or_default().to_owned();
        Some(Self {
            commit: text("commit"),
            ours: text("newBase"),
            theirs: text("theirs"),
            paths: payload["conflicts"]
                .as_array()
                .map(|all| {
                    all.iter()
                        .filter_map(|p| p.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default(),
        })
    }
}

/// The base of a task now, the base each of its checkpoints was made on, and
/// a conflicted rebase not resolved yet.
#[derive(Debug, Clone, Default)]
pub struct Bases {
    /// Base commit currently associated with the task's checkpoint chain.
    pub current: Option<String>,
    of: HashMap<String, String>,
    /// For a restore: the conflicted state that went with each checkpoint.
    conflict_of: HashMap<String, Option<Conflicted>>,
    /// Outstanding conflicted rebase, if its changes have not been resolved.
    pub conflict: Option<Conflicted>,
}

impl Bases {
    /// Reconstructs the current base and conflict history from task journal events.
    pub fn read(events: &[Event]) -> Self {
        let mut bases = Self::default();
        for event in events {
            let p = &event.payload;
            let text = |key: &str| p[key].as_str().filter(|v| !v.is_empty());
            match event.kind.as_str() {
                "task.created" => {
                    if let Some(base) = text("base") {
                        bases.current = Some(base.to_owned());
                        bases.mark(base);
                    }
                }
                "checkpoint.created" | "checkpoint.before_turn" => {
                    if let Some(commit) = text("commit") {
                        bases.mark(commit);
                    }
                }
                "task.rebased" => {
                    if let Some(backup) = text("backup") {
                        bases.mark(backup);
                    }
                    bases.current = text("newBase").map(str::to_owned).or(bases.current);
                    bases.conflict = Conflicted::from(p);
                    if let Some(commit) = text("commit") {
                        bases.mark(commit);
                    }
                }
                "checkpoint.restored" => {
                    if let Some(backup) = text("backup") {
                        bases.mark(backup);
                    }
                    if let Some(base) = text("base") {
                        bases.current = Some(base.to_owned());
                    }
                    let target = text("target").unwrap_or_default();
                    bases.conflict = bases.conflict_of.get(target).cloned().flatten();
                    if let (Some(conflict), Some(commit)) =
                        (bases.conflict.as_mut(), text("commit"))
                    {
                        // The folder holds that tree again, as a new commit.
                        conflict.commit = commit.to_owned();
                    }
                    if let Some(commit) = text("commit") {
                        bases.mark(commit);
                    }
                }
                _ => {}
            }
        }
        bases
    }

    /// `commit` was made while the task counted from the current base.
    fn mark(&mut self, commit: &str) {
        if let Some(base) = &self.current {
            self.of.insert(commit.to_owned(), base.clone());
        }
        self.conflict_of
            .insert(commit.to_owned(), self.conflict.clone());
    }

    /// The base `commit`, a checkpoint the journal names, was made on: what a
    /// restore to it or a fork from it counts from. The current base for a
    /// commit the journal does not name.
    pub fn of(&self, commit: &str) -> Option<&str> {
        self.of
            .get(commit)
            .or(self.current.as_ref())
            .map(String::as_str)
    }
}

/// The base of a task now: `task.created.base`, or where a rebase or a
/// restore since moved it. `None` for a task absent from the journal.
pub fn task_base(events: &[Event]) -> Option<String> {
    Bases::read(events).current
}

/// Whether `event` moved the base of its task: the changes applied before it
/// were counted from another commit.
pub fn moves_base(event: &Event) -> bool {
    match event.kind.as_str() {
        "task.rebased" => true,
        "checkpoint.restored" => event.payload.get("base").is_some(),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn event(seq: i64, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "t".into(),
            turn: None,
            kind: kind.into(),
            payload,
        }
    }

    #[test]
    fn a_journal_without_rebase_keeps_the_base_it_was_created_with() {
        let events = vec![
            event(1, "task.created", json!({ "base": "b0" })),
            event(2, "checkpoint.created", json!({ "commit": "c1" })),
            event(
                3,
                "checkpoint.restored",
                json!({ "target": "b0", "backup": "c2", "commit": "c3" }),
            ),
        ];
        let bases = Bases::read(&events);
        assert_eq!(bases.current.as_deref(), Some("b0"));
        assert_eq!(bases.of("c1"), Some("b0"));
        assert_eq!(bases.of("unknown"), Some("b0"));
        assert!(bases.conflict.is_none());
        assert!(!events.iter().any(moves_base));
        assert_eq!(task_base(&[]), None);
    }

    #[test]
    fn a_rebase_moves_the_base_and_a_restore_of_its_backup_brings_it_back() {
        let mut events = vec![
            event(1, "task.created", json!({ "base": "b0" })),
            event(2, "checkpoint.created", json!({ "commit": "c1" })),
            event(
                3,
                "task.rebased",
                json!({ "oldBase": "b0", "newBase": "b1", "backup": "c2", "commit": "c3",
                        "theirs": "f1", "conflicted": true, "conflicts": ["a.txt"] }),
            ),
        ];
        let bases = Bases::read(&events);
        assert_eq!(bases.current.as_deref(), Some("b1"));
        assert_eq!(bases.of("c1"), Some("b0"));
        assert_eq!(bases.of("c2"), Some("b0"));
        assert_eq!(bases.of("c3"), Some("b1"));
        let conflict = bases.conflict.clone().unwrap();
        assert_eq!(conflict.commit, "c3");
        assert_eq!(conflict.markers(), ["<<<<<<< b1", ">>>>>>> f1"]);

        // Resolved by a later checkpoint: the state stays until the content says so.
        events.push(event(4, "checkpoint.created", json!({ "commit": "c4" })));
        assert!(Bases::read(&events).conflict.is_some());

        events.push(event(
            5,
            "checkpoint.restored",
            json!({ "target": "c2", "backup": "c5", "commit": "c6", "base": "b0" }),
        ));
        let bases = Bases::read(&events);
        assert_eq!(bases.current.as_deref(), Some("b0"));
        assert!(bases.conflict.is_none(), "the backup had no conflict");
        assert_eq!(bases.of("c5"), Some("b1"));
        assert!(events.iter().filter(|e| moves_base(e)).count() == 2);

        // Back to the conflicted checkpoint: its state comes back with it.
        events.push(event(
            6,
            "checkpoint.restored",
            json!({ "target": "c3", "backup": "c7", "commit": "c8", "base": "b1" }),
        ));
        let bases = Bases::read(&events);
        assert_eq!(bases.current.as_deref(), Some("b1"));
        assert_eq!(bases.conflict.unwrap().commit, "c8");
    }
}
