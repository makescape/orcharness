//! A new task asked to work apart (`Placement::Worktree`) from a folder where sessions already
//! worked in place. Its repository may have been written by them, so an ordinary worktree, whose
//! git runs there all along, is refused (`worktree_slot`). When that repository was there before
//! them (`task/repository.rs`), the task works in a copy beside it instead ([`super::copy`]),
//! from the last commit as an ordinary worktree does, on a private history of its own.
//!
//! No journal names the copy until `task.created`. A note in the task's scratch folder does,
//! written before anything is made: a stop meanwhile leaves nothing beside the user's
//! repository ([`Harness::clear_cut_starts`]).

use super::copy::{Copy, NoCopy};
use super::fork::session_owned;
use crate::harness::placement::{self, FolderReason, Placement};
use crate::harness::systems::BoundSystem;
use crate::harness::task::{written_by_a_task, Identity, Start};
use crate::harness::{Harness, HarnessError, Task};
use crate::permissions::PermissionMode;
use orcharness_kernel_git as git;
use orcharness_kernel_python::DirectoryGrant;
use std::path::{Path, PathBuf};

/// The note, in the scratch folder of the task. Gone before its kernel, which writes there,
/// starts anything.
const NOTE: &str = "copy.json";

type NoStart = (NoCopy, &'static str);

impl Harness {
    /// Whether a new task asked to work apart from `folder`, where sessions worked in place,
    /// gets a copy of it, and why not.
    pub fn copy_on_request(&self, folder: &Path) -> Result<Result<(), NoStart>, HarnessError> {
        Ok(self.copy_for(folder, "")?.map(drop))
    }

    /// The copy of the user's checkout around `folder` for the new task `task_id`.
    fn copy_for(
        &self,
        folder: &Path,
        task_id: &str,
    ) -> Result<Result<Copy, NoStart>, HarnessError> {
        if session_owned(&self.config.data_dir, folder) {
            return Ok(Err((
                NoCopy::NoRepository,
                "this folder is that of a session without a project",
            )));
        }
        let folder = orcharness_kernel_platform::canonicalize(folder)?;
        Ok(self.copyable_checkout(&folder)?.map(|checkout| {
            let commit = checkout.head().to_owned();
            Copy::from_checkout(checkout, task_id, commit)
        }))
    }

    /// Default placement, its reason and whether an isolated start requires a protected
    /// copy. The folder announcement and admission must check the same common Git dir.
    pub fn placement_and_protection(
        &self,
        folder: &Path,
    ) -> Result<(Placement, Option<FolderReason>, bool), String> {
        let data = &self.config.data_dir;
        let (kind, reason) = placement::placement_and_reason(data, folder)?;
        let protected = match kind {
            Placement::Folder => reason == Some(FolderReason::InPlace),
            Placement::Worktree => {
                let common = git::common_dir(folder).map_err(|error| error.to_string())?;
                written_by_a_task(data, &common).is_some()
            }
        };
        Ok((kind, reason, protected))
    }

    fn worked_around(&self, folder: &Path) -> Result<bool, String> {
        let (_, _, protected) = self.placement_and_protection(folder)?;
        Ok(protected)
    }

    /// [`placement::confirmed`] for the new task `task_id`, and the folder it will work in when
    /// that is a copy beside the repository.
    pub fn place_for(
        &self,
        folder: &Path,
        expected: Placement,
        task_id: &str,
    ) -> Result<(Placement, Option<PathBuf>), String> {
        if expected == Placement::Worktree && self.worked_around(folder)? {
            return match self.copy_for(folder, task_id) {
                Ok(Ok(copy)) => Ok((expected, Some(copy.folder))),
                Ok(Err((_, why))) => Err(HarnessError::NoCopy(why.into()).to_string()),
                Err(error) => Err(error.to_string()),
            };
        }
        placement::confirmed(&self.config.data_dir, folder, expected).map(|place| (place, None))
    }

    /// Starts `task_id` in a copy of the user's checkout around `folder`, at its last commit:
    /// what is not committed there stays there, as for an ordinary worktree.
    pub fn create_task_in_copy(
        &self,
        folder: &Path,
        task_id: &str,
        mode: PermissionMode,
        identity: Identity,
        system: Option<BoundSystem>,
        directories: Vec<DirectoryGrant>,
    ) -> Result<Task, HarnessError> {
        let python = self.preflight(task_id)?;
        if !directories.is_empty() {
            self.check_extra_directories(folder, mode, &directories)?;
        }
        if !self.journal.task_events(task_id)?.is_empty() {
            return Err(HarnessError::TaskExists(task_id.into()));
        }
        self.clear_cut_start(task_id)?;
        let copy = self
            .copy_for(folder, task_id)?
            .map_err(|(_, why)| HarnessError::NoCopy(why.into()))?;
        if copy.taken() {
            return Err(HarnessError::NoCopy(
                "the folder it would work in already exists".into(),
            ));
        }
        let note = self.note_copy(task_id, &copy)?;
        let mut start = Start::new(mode, identity);
        start.system = system;
        start.held.extra = directories;
        start.copy = Some(copy.clone());
        let made = self.fork_copy(&copy, task_id, python, start);
        if made.is_err() && self.journal.task_events(task_id)?.is_empty() {
            if let Err(error) = self.clear_cut_copy(&copy) {
                // Noted still: the next opening, or the same start, tries again.
                eprintln!("[orcharness] copy that could not start left: {error}");
                return made;
            }
        }
        std::fs::remove_file(note)?;
        made
    }

    /// Says that the copy is being made for `task_id`, before anything of it is.
    fn note_copy(&self, task_id: &str, copy: &Copy) -> Result<PathBuf, HarnessError> {
        let note = self.scratch(task_id)?.join(NOTE);
        std::fs::write(&note, serde_json::to_vec(copy).unwrap_or_default())?;
        Ok(note)
    }

    /// Removes the copy that a stop cut while it was made for `task_id`, which never started.
    fn clear_cut_start(&self, task_id: &str) -> Result<(), HarnessError> {
        let note = self
            .config
            .data_dir
            .join("scratch")
            .join(task_id)
            .join(NOTE);
        let copy = match std::fs::read(&note) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            text => serde_json::from_slice::<Copy>(&text?).ok(),
        };
        // Its session started: the journal names the copy, whatever this file says.
        if self.journal.task_events(task_id)?.is_empty() {
            if let Some(copy) = copy {
                self.clear_cut_copy(&copy)?;
            }
        }
        Ok(std::fs::remove_file(note)?)
    }

    /// [`Self::clear_cut_start`] for every task, when a harness opens: no session runs yet. One
    /// that cannot be removed is said, and tried again at the next opening.
    pub fn clear_cut_starts(&self) {
        let Ok(entries) = std::fs::read_dir(self.config.data_dir.join("scratch")) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(task_id) = name.to_str().filter(|id| git::validate_task_id(id).is_ok()) else {
                continue;
            };
            if let Err(error) = self.clear_cut_start(task_id) {
                eprintln!("[orcharness] copy cut while it was made for {task_id} left: {error}");
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
