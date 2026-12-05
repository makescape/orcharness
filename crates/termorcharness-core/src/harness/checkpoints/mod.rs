//! Back to a checkpoint of a task, or a new task started from one (DEV-ESC-48).
//! A checkpoint is named as the journal knows it: by the turn it closed, `base`
//! for the start of the task, or by its commit, a backup of a restore included.
//!
//! - [`restore`]: the folder of the task back to a checkpoint, after a backup
//! - [`fork`]: a new task from a checkpoint, with a recap of the turns before it

mod fork;
mod restore;

pub use fork::Forked;
pub use restore::{CheckpointRestored, TurnEdit};

use super::HarnessError;
use termorcharness_store::journal::Event;

/// A checkpoint of a task the journal knows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Known {
    commit: String,
    /// The turn it closed, 0 for the base; `None` for what a restore made.
    turn: Option<u32>,
    /// The event that names it: a fork keeps the journal up to there.
    seq: i64,
}

impl Known {
    /// For the model.
    fn named(&self) -> String {
        match self.turn {
            Some(0) => "the start of the task".to_owned(),
            Some(n) => format!("the checkpoint of turn {n}"),
            None => format!("checkpoint {}", short(&self.commit)),
        }
    }

    /// For the user, in a commit message.
    fn label(&self) -> String {
        match self.turn {
            Some(0) => "départ de la tâche".to_owned(),
            Some(n) => format!("checkpoint du tour {n}"),
            None => format!("checkpoint {}", short(&self.commit)),
        }
    }

    /// The journal of the task up to this checkpoint, the end of its turn included.
    fn journal_until(&self, events: &[Event]) -> Vec<Event> {
        let turn = self.turn.filter(|n| *n > 0);
        let edits = termorcharness_store::turn_edits::TurnEdits::read(events);
        events
            .iter()
            .filter(|e| edits.keeps(e))
            .filter(|e| e.seq <= self.seq || (turn.is_some() && e.turn == turn))
            .cloned()
            .collect()
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// Every checkpoint of the journal, oldest first.
fn known(events: &[Event]) -> Vec<Known> {
    let mut found = Vec::new();
    let mut add = |commit: Option<&str>, turn: Option<u32>, seq: i64| {
        if let Some(commit) = commit.filter(|c| !c.is_empty()) {
            found.push(Known {
                commit: commit.to_owned(),
                turn,
                seq,
            });
        }
    };
    for event in events {
        let p = &event.payload;
        match event.kind.as_str() {
            "task.created" => add(p["base"].as_str(), Some(0), event.seq),
            "checkpoint.created" => add(p["commit"].as_str(), event.turn, event.seq),
            "checkpoint.before_turn" => add(p["commit"].as_str(), None, event.seq),
            "checkpoint.restored" | "task.rebased" => {
                add(p["backup"].as_str(), None, event.seq);
                add(p["commit"].as_str(), None, event.seq);
            }
            _ => {}
        }
    }
    found
}

/// The checkpoint `name` stands for: a turn number, `base`, or at least seven
/// characters of a commit the journal of the task names.
fn resolve(events: &[Event], name: &str) -> Result<Known, HarnessError> {
    let all = known(events);
    let unknown = |why: String| HarnessError::UnknownCheckpoint(why);
    let turns = || {
        let list: Vec<String> = all
            .iter()
            .filter_map(|k| k.turn.filter(|n| *n > 0))
            .map(|n| n.to_string())
            .collect();
        if list.is_empty() {
            "aucun tour n'en a encore".to_owned()
        } else {
            format!("tours qui en ont : {}", list.join(", "))
        }
    };
    let name = name.trim();
    if all.is_empty() {
        return Err(unknown("cette tâche est absente du journal".into()));
    }
    if name == "base" {
        return Ok(all[0].clone());
    }
    if let Ok(turn) = name.parse::<u32>() {
        return all
            .iter()
            .rev()
            .find(|k| k.turn == Some(turn))
            .cloned()
            .ok_or_else(|| {
                unknown(format!(
                    "le tour {turn} n'a pas de checkpoint ({})",
                    turns()
                ))
            });
    }
    let hex = name.len() >= 7 && name.len() <= 64 && name.bytes().all(|b| b.is_ascii_hexdigit());
    if hex {
        let name = name.to_ascii_lowercase();
        let matches: Vec<&Known> = all.iter().filter(|k| k.commit.starts_with(&name)).collect();
        let distinct = matches
            .iter()
            .map(|k| k.commit.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        if distinct.len() > 1 {
            return Err(unknown(format!(
                "{name} désigne plusieurs checkpoints : donne plus de caractères"
            )));
        }
        // The first that names it: a fork from it keeps the least of the journal.
        if let Some(found) = matches.first() {
            return Ok((*found).clone());
        }
    }
    Err(unknown(format!(
        "checkpoint inconnu : {name}. Un checkpoint se nomme par son tour ({}), `base` pour le \
         départ de la tâche, ou l'empreinte d'un checkpoint de son journal (7 caractères au moins)",
        turns()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn event(seq: i64, turn: Option<u32>, kind: &str, payload: Value) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "t".into(),
            turn,
            kind: kind.into(),
            payload,
        }
    }

    fn journal() -> Vec<Event> {
        vec![
            event(1, None, "task.created", json!({ "base": "b0b0b0b0b0" })),
            event(2, Some(1), "turn.started", json!({})),
            event(
                3,
                Some(1),
                "checkpoint.created",
                json!({ "commit": "a1a1a1a1a1" }),
            ),
            event(4, Some(1), "turn.finished", json!({})),
            event(5, Some(2), "turn.started", json!({})),
            event(6, Some(2), "turn.failed", json!({})),
            event(7, Some(3), "turn.started", json!({})),
            event(
                8,
                Some(3),
                "checkpoint.created",
                json!({ "commit": "a1a2c3c3c3" }),
            ),
            event(9, Some(3), "turn.finished", json!({})),
            event(
                10,
                None,
                "checkpoint.restored",
                json!({ "backup": "dddd0000dd", "commit": "eeee0000ee" }),
            ),
        ]
    }

    #[test]
    fn a_checkpoint_is_named_by_its_turn_the_base_or_its_commit() {
        let events = journal();
        assert_eq!(resolve(&events, "base").unwrap().commit, "b0b0b0b0b0");
        assert_eq!(resolve(&events, "0").unwrap().commit, "b0b0b0b0b0");
        let third = resolve(&events, "3").unwrap();
        assert_eq!((third.commit.as_str(), third.turn), ("a1a2c3c3c3", Some(3)));
        let backup = resolve(&events, "DDDD000").unwrap();
        assert_eq!((backup.turn, backup.seq), (None, 10));
        assert_eq!(resolve(&events, "eeee0000ee").unwrap().commit, "eeee0000ee");
        assert_eq!(resolve(&events, "a1a1a1a").unwrap().turn, Some(1));
    }

    #[test]
    fn an_unknown_or_ambiguous_checkpoint_is_refused_with_what_exists() {
        let events = journal();
        let message = |name: &str| resolve(&events, name).unwrap_err().to_string();
        assert!(
            message("2").contains("tours qui en ont : 1, 3"),
            "{}",
            message("2")
        );
        assert!(message("7").contains("le tour 7"));
        assert!(message("a1a").contains("checkpoint inconnu"), "too short");
        assert!(message("a1a1a1f").contains("checkpoint inconnu"));
        assert!(message("HEAD~1").contains("checkpoint inconnu"));
        assert!(message("a1a").contains("tours qui en ont : 1, 3"));
        let mut twice = events.clone();
        twice.push(event(
            11,
            Some(4),
            "checkpoint.created",
            json!({ "commit": "a1a2c3c3ff" }),
        ));
        assert!(resolve(&twice, "a1a2c3c")
            .unwrap_err()
            .to_string()
            .contains("plusieurs"));
        assert!(resolve(&[], "1").is_err());
    }

    #[test]
    fn a_fork_keeps_the_journal_up_to_the_end_of_the_turn_of_its_checkpoint() {
        let events = journal();
        let seqs = |name: &str| -> Vec<i64> {
            let known = resolve(&events, name).unwrap();
            known.journal_until(&events).iter().map(|e| e.seq).collect()
        };
        assert_eq!(seqs("1"), [1, 2, 3, 4]);
        assert_eq!(seqs("base"), [1]);
        assert_eq!(seqs("dddd0000dd"), (1..=10).collect::<Vec<_>>());
    }
}
