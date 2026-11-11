//! A task's work comes back to its repository only by this decision of the user.

use super::{Harness, HarnessError};
use escape_git::{apply_changes, read_history, GitError};
use escape_store::journal::Event;
use serde_json::json;
use std::path::Path;

/// What the user's working tree received, uncommitted.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applied {
    pub commit: String,
    pub files: Vec<String>,
}

/// The last checkpoint given to the repository: the next time starts from it,
/// so that a second application does not bring the same changes twice.
pub fn last_applied(events: &[Event]) -> Option<&str> {
    events
        .iter()
        .rev()
        .find(|e| e.kind == "task.changes_applied")
        .and_then(|e| e.payload["to"].as_str())
}

impl Harness {
    /// Applies what the task changed since its start, or since the last time,
    /// to the working tree of its repository. Only a task in a worktree has
    /// anything to bring back.
    pub fn apply_changes(&self, task_id: &str) -> Result<Applied, HarnessError> {
        let refused = |reason: &str| HarnessError::Apply(reason.to_owned());
        let events = self.journal.task_events(task_id)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused("tâche absente du journal"))?;
        let p = &created.payload;
        if p["inPlace"].as_bool() == Some(true) {
            return Err(refused("cette session travaille déjà dans son dossier"));
        }
        let field = |key: &str| {
            p[key]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| HarnessError::Apply(format!("task.created sans {key}")))
        };
        let (repo, base, reference) = (field("repo")?, field("base")?, field("checkpointRef")?);
        let repo = Path::new(repo);
        let commit =
            match read_history(repo, None, &["rev-parse", "--verify", "--quiet", reference]) {
                Ok(found) => found.trim().to_owned(),
                Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => String::new(),
                Err(error) => return Err(error.into()),
            };
        if commit.is_empty() {
            return Err(refused("aucun changement pour l’instant"));
        }
        let from = last_applied(&events).unwrap_or(base);
        if from == commit {
            return Err(refused("ces changements sont déjà dans le projet"));
        }
        let files = apply_changes(repo, from, &commit)
            .map_err(|error| HarnessError::Apply(error.to_string()))?;
        self.record(
            task_id,
            None,
            "task.changes_applied",
            json!({ "from": from, "to": commit, "files": files }),
        )?;
        Ok(Applied { commit, files })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(seq: i64, to: &str) -> Event {
        Event {
            seq,
            ts_ms: seq,
            task_id: "desk-task".into(),
            turn: None,
            kind: "task.changes_applied".into(),
            payload: json!({ "to": to }),
        }
    }

    #[test]
    fn the_last_application_is_where_the_next_one_starts() {
        assert_eq!(last_applied(&[]), None);
        assert_eq!(last_applied(&[applied(1, "a"), applied(2, "b")]), Some("b"));
    }
}
