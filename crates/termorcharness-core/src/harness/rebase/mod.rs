//! Assisted rebase (flag `changes.rebase`, experimental, off by default): when
//! the project's commit moved since a task's base, the user asks for the
//! task's change to be replayed on the project's current commit, so that
//! « Appliquer au projet » works again. Human-initiated only, like a restore:
//! no tool, no kernel call, never during a turn.
//!
//! The replay is a three-way merge in the object store (`merge-tree
//! --write-tree`: base = the task's base, ours = the project's commit, theirs =
//! the task's folder as it is). Clean: a backup checkpoint, then the merged
//! tree is laid out in the task's folder as a new checkpoint whose base is the
//! project's commit (`task.rebased`); restoring the backup undoes it, base
//! included. A conflict changes nothing and names its paths, unless the user
//! asks for the conflicts to be laid out: the folder then holds the markers,
//! and apply refuses until a checkpoint without them exists.
//!
//! - [`base`]: the base of a task as every reader of it gets it

mod base;
#[cfg(test)]
mod tests;

pub use base::{moves_base, task_base, Bases, Conflicted};

use super::resume::unfinished_turn;
use super::{Harness, HarnessError, Reopened, Task};
use crate::flags::Flag;
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;
use termorcharness_git::{
    check_merge_tree, dirty_files, files_with_markers, merge_trees, project_head, read_history,
    FileChange, GitError,
};
use termorcharness_store::journal::Event;

/// Paths a refusal names before « et N autres ».
const NAMED: usize = 10;
/// Paths a journal event keeps; the count says how many there were.
const JOURNALED: usize = 200;

/// What `task.rebased` journals.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Rebased {
    /// The project's commit the task counted from before.
    pub old_base: String,
    /// The project's commit it counts from now.
    pub new_base: String,
    /// The checkpoint of the folder just before: restoring it undoes this.
    pub backup: String,
    /// The checkpoint ref now, with the merged tree.
    pub commit: String,
    /// The task's folder as it was merged (the backup's tree, as a commit).
    pub theirs: String,
    /// Files the rebase wrote or removed in the task's folder.
    pub files: Vec<FileChange>,
    /// What differs from the new base now: what apply will bring.
    pub changes: Vec<FileChange>,
    /// Paths left with conflict markers; empty for a clean rebase.
    pub conflicts: Vec<String>,
    /// Files of the project's working copy that differ from its commit: apply
    /// still refuses on those it touches.
    pub project_dirty: Vec<String>,
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

/// `a, b, c et 4 autres`.
fn named(paths: &[String]) -> String {
    let mut text = paths
        .iter()
        .take(NAMED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > NAMED {
        text += &format!(" et {} autres", paths.len() - NAMED);
    }
    text
}

fn bounded(paths: &[String]) -> Vec<&String> {
    paths.iter().take(JOURNALED).collect()
}

fn refused(reason: impl Into<String>) -> HarnessError {
    HarnessError::Rebase(reason.into())
}

/// Why `apply` (or a publish) must refuse: a rebase laid out its conflicts and
/// the task's last checkpoint still is that tree, or still holds its markers
/// in one of the conflicting paths. `None` when no such rebase is pending.
pub fn unresolved_rebase(
    events: &[Event],
    repo: &Path,
    reference: &str,
) -> Result<Option<String>, GitError> {
    let Some(conflict) = Bases::read(events).conflict else {
        return Ok(None);
    };
    let current = match read_history(repo, None, &["rev-parse", "--verify", "--quiet", reference]) {
        Ok(found) => found.trim().to_owned(),
        Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => String::new(),
        Err(error) => return Err(error),
    };
    let unresolved = if current.is_empty() || current == conflict.commit {
        conflict.paths.clone()
    } else {
        files_with_markers(repo, &current, &conflict.markers(), &conflict.paths)?
    };
    Ok((!unresolved.is_empty()).then(|| {
        format!(
            "la reprise sur le commit {} du projet a laissé des conflits non résolus dans : {}. \
             Un tour doit les résoudre (un nouveau checkpoint sans leurs marqueurs), ou restaure \
             le checkpoint de sauvegarde de la reprise pour l'annuler",
            short(&conflict.ours),
            named(&unresolved)
        )
    }))
}

impl Harness {
    /// Replays the change of `task` on the project's current commit, between
    /// two turns: holding the task, no turn of it runs here, and one the
    /// journal says is running elsewhere refuses it. A conflict changes
    /// nothing unless `with_conflicts`: the merged tree is then laid out with
    /// its markers, for a later turn to resolve. The kernel restarts (its
    /// files changed under it) and the engine reads why with its next message.
    pub fn rebase_checkpoint(
        &self,
        task: &mut Task,
        with_conflicts: bool,
    ) -> Result<Rebased, HarnessError> {
        self.rebase_allowed()?;
        let project = (task.worktree.repo != task.worktree.path).then_some(&task.worktree.repo);
        let lock = project
            .map(|repo| super::apply::project_lock(repo))
            .transpose()?;
        let _project = lock
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(|p| p.into_inner()));
        let _project_file = project
            .map(|repo| super::apply::project_file_lock(repo))
            .transpose()?;
        let events = self.journal.task_events(&task.id)?;
        super::apply::ensure_apply_resolved(&events)?;
        super::assembly_recovery::ensure_resolved(&events)?;
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        self.worktree_task(&task.id, &events)?;
        let old = Bases::read(&events)
            .current
            .ok_or_else(|| refused(format!("{} : task.created sans base", task.id)))?;
        let repo = task.worktree.repo.clone();
        let head = project_head(&repo)?;
        let refuse = |reason: String, extra: Value| -> HarnessError {
            let mut payload = json!({ "reason": reason, "oldBase": old, "newBase": head });
            if let (Value::Object(payload), Value::Object(extra)) = (&mut payload, extra) {
                payload.extend(extra);
            }
            // Best effort: the refusal is what the caller must hear.
            let _ = self.record(&task.id, None, "task.rebase_refused", payload);
            refused(reason)
        };
        if head == old {
            return Err(refuse(
                format!(
                    "rien à faire : la tâche part déjà du commit actuel du projet ({})",
                    short(&head)
                ),
                json!({}),
            ));
        }
        if let Err(error) = check_merge_tree(&repo) {
            return Err(refuse(error.to_string(), json!({})));
        }
        // The folder as it is, on no ref: a conflict leaves the checkpoints as they were.
        let theirs = task.worktree.freeze_now(
            &format!("termorcharness {} · dossier avant la reprise", task.id),
            &task.scratch,
        )?;
        let merged = merge_trees(&repo, &old, &head, &theirs)?;
        let conflicted = !merged.conflicts.is_empty();
        if conflicted && !with_conflicts {
            return Err(refuse(
                format!(
                    "conflits entre la tâche et le commit {} du projet dans : {}. Rien n'a changé. \
                     Pour les poser dans le dossier de la tâche et les faire résoudre par un tour : \
                     termorcharness task rebase {} --with-conflicts",
                    short(&head),
                    named(&merged.conflicts),
                    task.id
                ),
                json!({
                    "conflicts": bounded(&merged.conflicts),
                    "conflictCount": merged.conflicts.len(),
                }),
            ));
        }
        let project_dirty = dirty_files(&repo)?;
        let backup = task.worktree.checkpoint(
            &format!(
                "termorcharness {} · avant la reprise sur {}",
                task.id,
                short(&head)
            ),
            &task.scratch,
        )?;
        let tree_of = |commit: &str| {
            read_history(&repo, None, &["rev-parse", &format!("{commit}^{{tree}}")])
                .map(|tree| tree.trim().to_owned())
        };
        if tree_of(&backup.commit)? != tree_of(&theirs)? {
            return Err(refuse(
                "le dossier de la tâche a changé pendant la reprise : rien n'est fait, réessaie"
                    .into(),
                json!({ "backup": backup.commit }),
            ));
        }
        let message = format!(
            "termorcharness {} · reprise sur le commit {} du projet",
            task.id,
            short(&head)
        );
        self.stop_rlm_jobs(task)?;
        let laid = match task.worktree.lay_out(
            &merged.tree,
            &backup.commit,
            &head,
            &message,
            &task.scratch,
        ) {
            Ok(laid) => laid,
            Err(error) => {
                let reason = error.to_string();
                let _ = self.record(
                    &task.id,
                    None,
                    "task.rebase_failed",
                    json!({ "oldBase": old, "newBase": head, "backup": backup.commit, "error": reason }),
                );
                return Err(refused(format!(
                    "{reason} (le checkpoint {} garde le dossier d'avant)",
                    short(&backup.commit)
                )));
            }
        };
        // Checkpoints, diffs and the search overlay count from the new base now.
        task.worktree.base = head.clone();
        self.follow_base(task);
        let changes = task.worktree.diff(&head, &laid.commit)?;
        task.kernel.shutdown();
        task.last_tree = None;
        let rebased = Rebased {
            old_base: old,
            new_base: head,
            backup: backup.commit,
            commit: laid.commit,
            theirs,
            files: laid.files,
            changes,
            conflicts: merged.conflicts,
            project_dirty,
        };
        let note = self.rebase_note(&rebased);
        let mut payload = serde_json::to_value(&rebased).unwrap_or_default();
        payload["conflicted"] = json!(conflicted);
        payload["conflicts"] = json!(bounded(&rebased.conflicts));
        payload["conflictCount"] = json!(rebased.conflicts.len());
        payload["projectDirty"] = json!(bounded(&rebased.project_dirty));
        payload["projectDirtyCount"] = json!(rebased.project_dirty.len());
        payload["kernelRestarted"] = json!(true);
        payload["note"] = json!(note);
        let epoch = self.record(&task.id, None, "task.rebased", payload)?.seq;
        self.invalidate_rlm_state(task, epoch)?;
        // The kept variables describe files that went back: none in the new kernel.
        task.rlm.variables.discard();
        task.add_note(note);
        Ok(rebased)
    }

    /// The same for a task that is not open: reopened, rebased, then closed.
    /// The engine that reopens it reads the rebase in its recap.
    pub fn rebase_task(
        &self,
        task_id: &str,
        with_conflicts: bool,
    ) -> Result<Rebased, HarnessError> {
        self.rebase_allowed()?;
        let events = self.journal.task_events(task_id)?;
        super::apply::ensure_apply_resolved(&events)?;
        super::assembly_recovery::ensure_resolved(&events)?;
        // Before reopening, which would close that turn as interrupted.
        if let Some(turn) = unfinished_turn(&events) {
            return Err(HarnessError::TurnRunning(turn));
        }
        self.worktree_task(task_id, &events)?;
        let Reopened { mut task, .. } = self.reopen_task(task_id)?;
        let rebased = self.rebase_checkpoint(&mut task, with_conflicts);
        self.close_task(task)?;
        rebased
    }

    /// The open task's `termorcharness.grep` index and overlay start again from its base
    /// now (`task.worktree.base`): the index of that commit is built (or opened, it
    /// is shared by commit) in the background, as when a task opens; until it is
    /// ready, a search reads the files. Without the index (flag off) nothing changes.
    pub(in crate::harness) fn follow_base(&self, task: &mut Task) {
        if task
            .search
            .as_ref()
            .and_then(|s| s.index_status())
            .is_none()
        {
            return;
        }
        let Ok(common_dir) = task.worktree.common_dir() else {
            // Kept as it is: answers stay right, the overlay diffs against the old base.
            return;
        };
        // The old one first: its watch removes the cookie folder the new one uses.
        task.search = None;
        task.search = self.search_for(&task.worktree, common_dir, &task.id);
    }

    fn rebase_allowed(&self) -> Result<(), HarnessError> {
        if self.config.flags.on(Flag::ChangesRebase) {
            return Ok(());
        }
        Err(refused(format!(
            "la reprise sur le commit actuel du projet est expérimentale et coupée : active le \
             flag {} (flags.json du dossier de données, {} ou --flag {})",
            Flag::ChangesRebase.name(),
            crate::flags::FLAGS_ENV,
            Flag::ChangesRebase.name()
        )))
    }

    /// Only a worktree task of a git repository has a project commit to
    /// replay on; a refusal for another task is journaled under it.
    fn worktree_task(&self, task_id: &str, events: &[Event]) -> Result<(), HarnessError> {
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| refused(format!("{task_id} est absente du journal")))?;
        let p = &created.payload;
        let reason = if p["inPlace"].as_bool() != Some(true) {
            return Ok(());
        } else if p["gitDir"].as_str().is_some_and(|d| !d.is_empty()) && self.in_sessions(p) {
            "une session sans projet n'a pas de commit de projet sur lequel rejouer ses changements"
        } else {
            "cette session travaille sur place dans son dossier : il n'y a pas de worktree à \
             rejouer sur le projet"
        };
        let _ = self.record(
            task_id,
            None,
            "task.rebase_refused",
            json!({ "reason": reason }),
        );
        Err(refused(reason))
    }

    fn in_sessions(&self, p: &Value) -> bool {
        let folder = Path::new(p["worktree"].as_str().unwrap_or_default());
        let folder =
            termorcharness_platform::canonicalize(folder).unwrap_or_else(|_| folder.into());
        termorcharness_platform::canonicalize(self.config.data_dir.join("sessions"))
            .is_ok_and(|root| folder.starts_with(root))
    }

    /// For the engine, with its next message.
    fn rebase_note(&self, rebased: &Rebased) -> String {
        let mut note = format!(
            "Between turns, the user replayed the task's changes on the project's current commit \
             {} (the task started from {}): files the project changed meanwhile are in the task \
             folder now ({} file(s) written or removed). The folder as it was is kept in \
             checkpoint {}. The kernel restarted: variables and imports of earlier cells are gone.",
            short(&rebased.new_base),
            short(&rebased.old_base),
            rebased.files.len(),
            short(&rebased.backup),
        );
        if !rebased.conflicts.is_empty() {
            note += &format!(
                " The replay has conflicts: these files hold conflict markers (`<<<<<<< {}` for \
                 the project's side, `>>>>>>> {}` for yours) and must be resolved before the \
                 changes can be applied: {}. A binary file in conflict holds the project's \
                 version.",
                rebased.new_base,
                rebased.theirs,
                rebased
                    .conflicts
                    .iter()
                    .take(JOURNALED)
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        note
    }
}
