//! A new task started from a checkpoint of another. A task on a repository
//! gets a new worktree at that checkpoint; a session without a project gets a
//! new folder of its own with the files of that checkpoint. A folder of the
//! user worked in place is refused: the fork would work in the same folder as
//! its source, or in a copy away from the user's folder.

use super::{resolve, Copy, Known};
use crate::engine::DEFAULT_ACCOUNT;
use crate::harness::placement::{remove_session_folder, session_folder};
use crate::harness::resume::{fork_recap, journaled_account, journaled_instance, journaled_mode};
use crate::harness::taint::Taint;
use crate::harness::task::{Identity, Start, PLACEMENT};
use crate::harness::{Harness, HarnessError, KernelPython, Task};
use orcharness_kernel_git::{export_tree, Worktree};
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// Task forked from a previous checkpoint, along with context for its engine.
pub struct Forked {
    /// New task initialized from the selected source snapshot.
    pub task: Task,
    /// For the engine's instructions, as for a reopened task: what the turns of
    /// the source up to the checkpoint asked and answered.
    pub recap: String,
}

/// Where a fork comes from.
pub(super) struct Origin<'a> {
    pub source: &'a str,
    /// The journal of the source, whole.
    pub events: &'a [Event],
    /// Its `task.created`.
    pub created: &'a Value,
    /// The files the fork starts with.
    pub known: &'a Known,
    /// What the fork may have read of the source, for its taint.
    pub read: &'a [Event],
    /// The worktree it works in, when the source works in the user's own folder.
    pub copy: Option<&'a Copy>,
}

impl Harness {
    /// Starts `task_id` from `checkpoint` of `source` (a turn, `base`, or a
    /// commit its journal names), with the mode and account the source has.
    /// The source keeps its folder and its turns: a fork only reads its
    /// history, so it may run. `task.created` of the fork says where it comes
    /// from (`forkedFrom`, with the recap), `task.forked` of the source where
    /// it went. What tainted the source up to the checkpoint taints the fork:
    /// the recap carries what those turns read.
    pub fn fork_task(
        &self,
        source: &str,
        checkpoint: &str,
        task_id: &str,
    ) -> Result<Forked, HarnessError> {
        let python = self.preflight(task_id)?;
        if !self.journal.task_events(task_id)?.is_empty() {
            return Err(HarnessError::TaskExists(task_id.into()));
        }
        let events = self.journal.task_events(source)?;
        let created = events
            .iter()
            .find(|e| e.kind == "task.created")
            .ok_or_else(|| HarnessError::Fork(format!("{source} is missing from the journal")))?;
        let known = resolve(&events, checkpoint)?;
        let until = known.journal_until(&events);
        let recap = fork_recap(
            crate::harness::fresh::fork(&events, &until),
            source,
            &known.named(),
        );
        let origin = Origin {
            source,
            events: &events,
            created: &created.payload,
            known: &known,
            read: &until,
            copy: None,
        };
        let forked_from = json!({
            "task": source, "checkpoint": known.commit, "turn": known.turn, "recap": recap,
        });
        let task = self.fork_from(origin, forked_from, task_id, python)?;
        self.record(
            source,
            None,
            "task.forked",
            json!({ "to": task_id, "checkpoint": known.commit, "turn": known.turn }),
        )?;
        Ok(Forked { task, recap })
    }

    /// Makes `task_id` from what `origin` says of its source, whose journal is only read.
    /// `forked_from` goes in its `task.created`, with the recap its engine starts from.
    pub(super) fn fork_from(
        &self,
        origin: Origin<'_>,
        forked_from: Value,
        task_id: &str,
        python: KernelPython,
    ) -> Result<Task, HarnessError> {
        let Origin {
            source,
            events,
            created: p,
            known,
            read,
            copy,
        } = origin;
        if crate::harness::offline::journaled(p)? {
            return Err(HarnessError::Fork(
                "an offline session cannot be copied: its copy would have a way out".into(),
            ));
        }
        let account = journaled_account(events);
        let mut system = self.reopen_system(source, p)?;
        if let (Some(system), Some(coordinator)) = (
            &mut system,
            crate::harness::workers::journaled_coordinator(p),
        ) {
            let events = self.journal.task_events(&coordinator)?;
            if !events.iter().any(|event| event.kind == "task.created") {
                return Err(HarnessError::Fork("coordinator not found".into()));
            }
            system.inherited_mode = Some(system.mode(journaled_mode(&events)));
        }
        let start = Start {
            mode: journaled_mode(events),
            // The source's instance as journaled; none for an older one, resolved by
            // its reader from engine and account as the source's is.
            identity: Identity {
                account: (account != DEFAULT_ACCOUNT).then(|| account.to_owned()),
                instance: journaled_instance(events).map(str::to_owned),
                engine: None,
            },
            forked_from: Some(forked_from),
            // A fork answers to the user, never to the coordinator of its source.
            worker: None,
            copy: None,
            system,
            held: Default::default(),
        };
        // The base the checkpoint was made on: a rebase may have moved it since.
        let base = crate::harness::rebase::Bases::read(events)
            .of(&known.commit)
            .map(str::to_owned);
        let git_dir = p["gitDir"].as_str().filter(|v| !v.is_empty());
        let mut task = match (copy, git_dir) {
            (Some(copy), _) => self.fork_copy(copy, task_id, python, start)?,
            (None, Some(git_dir)) => self.fork_folder(p, git_dir, known, task_id, python, start)?,
            (None, None) if p["inPlace"].as_bool() == Some(true) => {
                return Err(HarnessError::Fork(
                    "a task started in place in a container cannot be forked".into(),
                ))
            }
            (None, None) => {
                self.fork_worktree(p, base.as_deref(), known, task_id, python, start)?
            }
        };
        task.taint = Taint::journaled(read);
        self.record_fork_taint(&task.taint, source, task_id)?;
        Ok(task)
    }

    /// What tainted the source taints its fork, which may hold what those turns read.
    pub(super) fn record_fork_taint(
        &self,
        taint: &Taint,
        source: &str,
        task_id: &str,
    ) -> Result<(), HarnessError> {
        for taint in taint.sources() {
            self.record(
                task_id,
                None,
                "task.tainted",
                json!({ "source": taint, "toolId": null, "forkedFrom": source }),
            )?;
        }
        Ok(())
    }

    /// A worktree of the source's repository at the checkpoint, its base the
    /// project's: the fork's changes count from where the source started.
    fn fork_worktree(
        &self,
        p: &Value,
        base: Option<&str>,
        known: &Known,
        task_id: &str,
        python: KernelPython,
        start: Start,
    ) -> Result<Task, HarnessError> {
        let field = |name: &str| {
            p[name]
                .as_str()
                .filter(|v| !v.is_empty())
                .ok_or_else(|| HarnessError::Fork(format!("task.created without {name}")))
        };
        let (repo, created) = (field("repo")?, field("base")?);
        let base = base.unwrap_or(created);
        let user = self.user_rules(start.engine())?;
        let repo = orcharness_kernel_platform::canonicalize(repo)?;
        let _placement = PLACEMENT.lock().unwrap_or_else(|p| p.into_inner());
        self.check_worktree_start(&repo, task_id, &start)?;
        let (path, scratch) = self.worktree_slot(&repo, task_id)?;
        let worktree = Worktree::fork(&repo, &path, task_id, base, &known.commit)?;
        let dir = p["rules"]["dir"].as_str().unwrap_or_default();
        self.start_task(worktree, scratch, task_id, python, None, start, (dir, user))
    }

    /// A new session without a project, with the files of the checkpoint.
    fn fork_folder(
        &self,
        p: &Value,
        git_dir: &str,
        known: &Known,
        task_id: &str,
        python: KernelPython,
        start: Start,
    ) -> Result<Task, HarnessError> {
        let data = &self.config.data_dir;
        let folder = p["worktree"]
            .as_str()
            .map(PathBuf::from)
            .unwrap_or_default();
        if !session_owned(data, &folder) {
            return Err(HarnessError::Fork(format!(
                "{} is a folder of yours, worked in place: a fork would work there along with the \
                 original session, or in a copy far from your folder. Go back to this \
                 checkpoint instead (task restore), or start a session without a project",
                folder.display()
            )));
        }
        // Only the name of the journaled history: it cannot lead elsewhere.
        let history = Path::new(git_dir)
            .file_name()
            .map(|name| data.join("repos").join(name))
            .ok_or_else(|| HarnessError::Fork("task.created without gitDir".into()))?;
        // Before the session folder, the export and the index are made: where the fork and
        // its history will be, judged where links lead (a `repos` moved by a link).
        let confined = self.confined_start(start.mode, start.system.as_ref());
        let dest =
            orcharness_kernel_sandbox::resolve_existing(&data.join("sessions").join(task_id))
                .map_err(orcharness_kernel_python::KernelError::Sandbox)?;
        // The source's history, then the fork's own (named after its folder), whose entry
        // may lead elsewhere by itself.
        self.check_grants(task_id, &dest, &history, confined)?;
        // Named as `start_in_folder` will name it once the folder is made.
        let own_history =
            crate::harness::task::folder_history(data, &data.join("sessions").join(task_id))?;
        self.check_grants(task_id, &dest, &own_history, confined)?;
        let index = self.scratch(task_id)?.join("fork.index");
        // Made here or not at all: a folder that was there is not ours to fill or remove.
        std::fs::create_dir_all(data.join("sessions"))?;
        match std::fs::create_dir(data.join("sessions").join(task_id)) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(HarnessError::TaskExists(task_id.into()))
            }
            done => done?,
        }
        let dest = session_folder(data, task_id).map_err(HarnessError::Fork)?;
        if let Err(error) = export_tree(&history, &known.commit, &dest, &index) {
            let _ = remove_session_folder(data, task_id);
            return Err(error.into());
        }
        let user = self.user_rules(start.engine())?;
        self.start_in_folder(&dest, task_id, python, user, start)
    }
}

/// Whether `folder` is one the harness made for a session without a project, rather than
/// one of the user's.
pub(super) fn session_owned(data: &Path, folder: &Path) -> bool {
    // Compare both canonical paths in the same form. On Windows the simplified
    // canonical paths can have different prefixes when only the child is long.
    std::fs::canonicalize(folder).is_ok_and(|folder| {
        std::fs::canonicalize(data.join("sessions")).is_ok_and(|root| folder.starts_with(root))
    })
}

#[cfg(test)]
mod tests {
    use crate::harness::{Harness, HarnessConfig, HarnessError, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use serde_json::json;
    use std::sync::Arc;

    #[cfg(windows)]
    #[test]
    fn a_long_windows_session_folder_can_be_forked_again() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let prefix = dir.path().to_string_lossy().encode_utf16().count();
        let data = dir
            .path()
            .join("x".repeat(220usize.saturating_sub(prefix)))
            .join("data");
        let harness = Harness::open(
            HarnessConfig::new(&data),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let source = super::session_folder(&data, "source").unwrap();
        std::fs::write(source.join("example.txt"), "preserved").unwrap();
        let task = harness.create_task_in_folder(&source, "source").unwrap();
        harness.close_task(task).unwrap();

        let long = "fork".repeat(16);
        let first = harness.fork_task("source", "base", &long).unwrap();
        assert!(
            data.join("sessions")
                .to_string_lossy()
                .encode_utf16()
                .count()
                < 260
        );
        assert!(
            first
                .task
                .worktree
                .path
                .to_string_lossy()
                .encode_utf16()
                .count()
                > 260
        );
        harness.close_task(first.task).unwrap();
        let second = harness.fork_task(&long, "base", "second-fork").unwrap();
        assert_eq!(
            std::fs::read_to_string(second.task.worktree.path.join("example.txt")).unwrap(),
            "preserved"
        );
        harness.close_task(second.task).unwrap();
    }

    /// Refused before anything is made: no folder, no journal for the fork.
    #[test]
    fn a_task_run_in_place_in_a_container_or_absent_is_not_forked() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let harness = Harness::open(
            HarnessConfig::new(&data),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let created = json!({ "inPlace": true, "base": "b0b0b0b", "repo": "/bench/repo" });
        harness
            .record("bench-1", None, "task.created", created)
            .unwrap();
        let refused = harness.fork_task("bench-1", "base", "bench-2").err();
        assert!(
            matches!(&refused, Some(HarnessError::Fork(why)) if why.contains("container")),
            "{refused:?}"
        );
        let absent = harness.fork_task("absent-1", "base", "bench-3").err();
        assert!(matches!(absent, Some(HarnessError::Fork(_))), "{absent:?}");
        let bad_id = harness.fork_task("bench-1", "base", "../out").err();
        assert!(bad_id.is_some());
        for id in ["bench-2", "bench-3"] {
            assert!(harness.journal.task_events(id).unwrap().is_empty());
            assert!(!data.join("sessions").join(id).exists());
            assert!(!data.join("worktrees").join(id).exists());
        }
    }
}
