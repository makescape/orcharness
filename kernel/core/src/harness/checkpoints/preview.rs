//! What the files of a task would become, for a client that shows it before it asks: the files
//! the last turn would give back, those a turn put back would write again, and what a variant
//! can take along. Nothing is written but in the scratch directory of the task; what is asked
//! then is checked again, on the files as they are at that time.

use super::history::{
    in_user_folder, select, Target, TurnChange, TurnFiles, TurnHistoryRefused, TurnRef,
};
use super::variant::VariantRefusal;
use crate::harness::{Harness, HarnessError};
use orcharness_kernel_git::Worktree;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// What happens to a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileEffect {
    /// It is written where there is none.
    Created,
    /// Its content or its executable bit changes.
    Rewritten,
    /// It goes.
    Removed,
}

impl FileEffect {
    pub(super) fn of(status: &str) -> Self {
        match status {
            "A" => Self::Created,
            "D" => Self::Removed,
            _ => Self::Rewritten,
        }
    }
}

/// What `restore` would do now for one turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestorePreview {
    /// The files, by path.
    pub files: Vec<(String, FileEffect)>,
    /// It would be refused as things are.
    pub refused: Option<TurnHistoryRefused>,
}

/// What a change of the history would do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryPreview {
    /// For the turn an undo takes back.
    pub undo: Option<RestorePreview>,
    /// For the turn a redo puts back.
    pub redo: Option<RestorePreview>,
    /// The files Git does not track that a variant can copy when they are named.
    pub untracked: Vec<String>,
    /// Why this session has no variant with its current files.
    pub no_variant: Option<(VariantRefusal, String)>,
}

/// An index of its own for each reading: two clients may look at once.
static READING: AtomicU64 = AtomicU64::new(0);

impl Harness {
    /// Reads the folder of `task_id`; `None` while a turn runs or a message waits. `undo` and
    /// `redo`: the turns of [`super::TurnHistory`].
    pub fn preview_turn_history(
        &self,
        task_id: &str,
        undo: Option<&TurnRef>,
        redo: Option<&TurnRef>,
    ) -> Result<Option<HistoryPreview>, HarnessError> {
        let events = self.known_task(task_id)?;
        let cut = self.cut_turn(task_id, &events)?;
        let cut = cut.as_ref();
        if super::history::running_reason(&events, cut).is_some()
            || super::pending_restore(&events).is_some()
        {
            return Ok(None);
        }
        let created = events
            .iter()
            .find(|event| event.kind == "task.created")
            .map(|event| &event.payload)
            .ok_or_else(|| {
                HarnessError::Reopen(format!("{task_id} is missing from the journal"))
            })?;
        let text = |name: &str| created[name].as_str().unwrap_or_default();
        let (folder, git_dir) = (Path::new(text("worktree")), text("gitDir"));
        let in_place = in_user_folder(&self.config.data_dir, &events);
        let (untracked, no_variant) = if in_place {
            match self.copyable(created)? {
                Ok(untracked) => (untracked, None),
                Err(refused) => (Vec::new(), Some(refused)),
            }
        } else if !folder.is_dir() {
            let reason = "the folder of this session is gone".to_owned();
            (Vec::new(), Some((VariantRefusal::SourceMissing, reason)))
        } else {
            (Vec::new(), None)
        };
        let mut preview = HistoryPreview {
            undo: None,
            redo: None,
            untracked,
            no_variant,
        };
        if !folder.is_dir() {
            return Ok(Some(preview));
        }
        let base = crate::harness::rebase::task_base(&events).unwrap_or_default();
        let worktree = if git_dir.is_empty() {
            Worktree::reopen(Path::new(text("repo")), folder, task_id, &base)?
        } else {
            Worktree::reopen_in_place(folder, Path::new(git_dir), task_id, &base)?
        };
        if git_dir.is_empty() {
            preview.untracked = worktree.untracked()?;
        }
        for (turn, redo) in [(undo, false), (redo, true)] {
            let Some(turn) = turn else { continue };
            let asked = TurnChange {
                redo,
                expected_turn: turn.turn,
                files: Some(TurnFiles::Restore),
                key: None,
            };
            let found = match select(&self.config.data_dir, &events, &asked, cut) {
                Err(refused) => refused_preview(refused),
                Ok(Target::Keep) => continue,
                Ok(Target::Folder) => {
                    match self.plan_in_place(task_id, &worktree, &events, &asked)? {
                        Err(refused) => refused_preview(refused),
                        Ok(plan) => RestorePreview {
                            files: plan.map(|plan| plan.files()).unwrap_or_default(),
                            refused: None,
                        },
                    }
                }
                Ok(Target::Checkpoint(known)) => {
                    self.whole_folder(task_id, &worktree, &known.commit)?
                }
            };
            *(if redo {
                &mut preview.redo
            } else {
                &mut preview.undo
            }) = Some(found);
        }
        Ok(Some(preview))
    }

    /// Everything that differs from `target`, what was changed by hand since included: the
    /// harness made this folder, and it goes back whole.
    fn whole_folder(
        &self,
        task_id: &str,
        worktree: &Worktree,
        target: &str,
    ) -> Result<RestorePreview, HarnessError> {
        let number = READING.fetch_add(1, Ordering::Relaxed);
        let index = self
            .scratch(task_id)?
            .join(format!("preview-{number}.index"));
        let now = worktree.snapshot(&index);
        let _ = std::fs::remove_file(&index);
        let files = worktree.diff(&now?, target)?;
        Ok(RestorePreview {
            files: files
                .into_iter()
                .map(|file| (file.path, FileEffect::of(&file.status)))
                .collect(),
            refused: None,
        })
    }
}

fn refused_preview(refused: TurnHistoryRefused) -> RestorePreview {
    RestorePreview {
        files: Vec::new(),
        refused: Some(refused),
    }
}
