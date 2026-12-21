//! Grants: a human answer that covers the same request beyond its card, for
//! the rest of the turn or of the task. In memory only, per task, forgotten
//! when the task closes; every use is journaled with the card it comes from.
use crate::permissions::Scope;
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Grant {
    /// Request key (`tool:run_code`, `host:fs.write`…).
    pub key: String,
    pub card_id: String,
    pub scope: Scope,
    /// Turn of the card; a `Turn` grant covers this turn only.
    pub turn: u32,
}

#[derive(Default)]
pub(super) struct Grants(HashMap<String, Vec<Grant>>);

impl Grants {
    /// A `Once` answer covers nothing beyond its card: it is not kept.
    pub fn add(&mut self, task_id: &str, grant: Grant) {
        if matches!(grant.scope, Scope::Task | Scope::Turn) {
            self.0.entry(task_id.into()).or_default().push(grant);
        }
    }

    pub fn covering(&self, task_id: &str, turn: u32, key: &str) -> Option<&Grant> {
        self.0.get(task_id)?.iter().find(|g| {
            g.key == key
                && match g.scope {
                    Scope::Task => true,
                    Scope::Turn => g.turn == turn,
                    Scope::Once | Scope::Project => false,
                }
        })
    }

    pub fn forget(&mut self, task_id: &str) {
        self.0.remove(task_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant(scope: Scope, turn: u32) -> Grant {
        Grant {
            key: "tool:run_code".into(),
            card_id: "card-1".into(),
            scope,
            turn,
        }
    }

    #[test]
    fn a_turn_grant_covers_its_turn_and_key_in_its_task_only() {
        let mut grants = Grants::default();
        grants.add("t", grant(Scope::Turn, 2));
        assert!(grants.covering("t", 2, "tool:run_code").is_some());
        assert!(grants.covering("t", 3, "tool:run_code").is_none());
        assert!(grants.covering("t", 2, "host:fs.write").is_none());
        assert!(grants.covering("other", 2, "tool:run_code").is_none());
    }

    #[test]
    fn a_task_grant_lasts_until_the_task_is_forgotten() {
        let mut grants = Grants::default();
        grants.add("t", grant(Scope::Task, 1));
        assert!(grants.covering("t", 9, "tool:run_code").is_some());
        grants.forget("t");
        assert!(grants.covering("t", 9, "tool:run_code").is_none());
    }

    #[test]
    fn a_once_answer_is_not_kept() {
        let mut grants = Grants::default();
        grants.add("t", grant(Scope::Once, 1));
        assert!(grants.covering("t", 1, "tool:run_code").is_none());
    }
}
