//! Deleting a closed task, on the user's request: nothing of it stays in the
//! data directory, in the journal or in its repository, but the numbers of its usage
//! (`usage.retained`: tokens and cost per slot, no content). What is removed is
//! named from the data directory, never taken whole from the journal: a task
//! run in the user's folder leaves that folder alone, but for the copy the harness made for
//! it (`checkpoints/copy.rs`), if it holds nothing more. The tasks of one folder
//! share a private history: it goes with the last of them.
use super::checkpoints::{Copy, CopyKept, KeptCopy};
use super::task::{mark_worked, unmark_worked, FOLDER_HISTORY};
use super::{Harness, HarnessError};
use orcharness_kernel_git as git;
use orcharness_kernel_store::journal::Event;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

fn remove_dir(path: &Path) -> Result<(), HarnessError> {
    match std::fs::remove_dir_all(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

impl Harness {
    /// The caller stops the task first. The journal goes last: a deletion that
    /// failed halfway can be asked again, and asking twice changes nothing.
    pub fn delete_task(&self, task_id: &str) -> Result<(), HarnessError> {
        self.delete_task_and_copy(task_id).map(drop)
    }

    /// [`Self::delete_task`], which gives back the copy it left: the one the harness made of
    /// the user's folder, when it holds more than it started with.
    pub fn delete_task_and_copy(&self, task_id: &str) -> Result<Option<KeptCopy>, HarnessError> {
        git::validate_task_id(task_id)?;
        #[cfg(feature = "orchestration")]
        self.guard_mission_deletion(task_id)?;
        let initial = self.journal.task_events(task_id)?;
        let original = initial.iter().find(|event| event.kind == "task.created");
        // A concurrent application in another host uses this same project lock.
        // Folder sessions and repositories that no longer exist retain their
        // existing deletion path; they cannot start a project application.
        let project = original
            .filter(|event| event.payload["inPlace"].as_bool() != Some(true))
            .filter(|event| event.payload["gitDir"].as_str().is_none_or(str::is_empty))
            .and_then(|event| event.payload["repo"].as_str())
            .map(Path::new)
            .filter(|repo| git::common_dir(repo).is_ok());
        let lock = project.map(super::apply::project_lock).transpose()?;
        let _project = lock
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(|p| p.into_inner()));
        let _project_file = project.map(super::apply::project_file_lock).transpose()?;
        let _mail = self.mail.lock().unwrap_or_else(|p| p.into_inner());
        let events = self.journal.task_events(task_id)?;
        let current = events.iter().find(|event| event.kind == "task.created");
        if original.map(|event| event.seq) != current.map(|event| event.seq) {
            return Err(HarnessError::Apply(
                "the task changed during the deletion; try again".into(),
            ));
        }
        match super::apply::pending_apply(&events) {
            Ok(Some(_)) => {
                return Err(HarnessError::Apply(
                    "apply interrupted: reconcile the files before deleting the task".into(),
                ))
            }
            Err(reason) => return Err(HarnessError::Apply(reason.into())),
            Ok(None) => {}
        }
        let _exclusive = self.exclude_worktree_readers(task_id)?;
        // The journal goes with the task: this line alone will say it was there.
        #[cfg(unix)]
        self.audit(crate::audit::Entry::new("session.deleted").session(task_id))?;
        self.delete_runtime(task_id)?;
        self.delete_native_sessions(task_id, &events)?;
        self.forget_secrets(task_id);
        self.projects().remove(task_id);
        self.rooted().remove(task_id);
        self.proxies().remove(task_id);
        let data = &self.config.data_dir;
        let worktree = data.join("worktrees").join(task_id);
        let created = events.iter().find(|e| e.kind == "task.created");
        let repo = created
            .filter(|e| e.payload["inPlace"].as_bool() != Some(true))
            .and_then(|e| e.payload["repo"].as_str())
            .map(PathBuf::from);
        if let Some(repo) = repo {
            git::remove_task(&repo, &worktree, task_id)?;
        }
        let copy = created.and_then(|e| Copy::of_task(&e.payload));
        let kept = match (&copy, created.and_then(history_name)) {
            // Used by another session: it stays, as the history below does.
            (Some(copy), Some(name)) if self.history_in_use(&name, task_id)? => {
                Some(copy.kept(CopyKept::Shared))
            }
            (Some(copy), _) => {
                // One moved aside by a release goes back first, or goes for good.
                self.settle_copy_release(task_id, copy)?;
                copy.remove(task_id)?
            }
            (None, _) => None,
        };
        if let Some(name) = created.and_then(history_name) {
            let history = data.join("repos").join(&name);
            if history.is_dir() {
                let _history = FOLDER_HISTORY.lock().unwrap_or_else(|p| p.into_inner());
                git::remove_checkpoints(&history, task_id)?;
                if !self.history_in_use(&name, task_id)? {
                    // Before the history: a folder from before the mark gets it here.
                    if let Some(folder) = created.and_then(|e| e.payload["repo"].as_str()) {
                        mark_worked(data, Path::new(folder), &name)?;
                    }
                    git::forget_separate(&history);
                    remove_dir(&history)?;
                }
            }
            if copy.is_some() && kept.is_none() {
                // Only this session worked there, and the folder is gone.
                unmark_worked(data, &history)?;
            }
        }
        self.grants().forget(task_id);
        for dir in [
            worktree,
            super::release::aside_path(data, task_id),
            // A task run in place in a container keeps its own, unjournaled.
            data.join("repos").join(task_id),
            data.join("scratch").join(task_id),
            data.join("index").join("cookies").join(task_id),
            data.join("runtime-context").join(task_id),
            self.adopted_folder(task_id),
            data.join(super::roots::BLOBS).join(task_id),
            self.kernel_state_dir(task_id),
        ] {
            remove_dir(&dir)?;
        }
        self.transcripts.remove(task_id)?;
        // A project-less session's files must survive an early refusal (such as
        // an interrupted apply). Keep the journal until its folder is removed.
        remove_dir(&data.join(super::placement::SESSIONS).join(task_id))?;
        // Its usage outlives it, counted from its events as the transaction that deletes
        // them reads them, a report appended since `events` included: the usage page
        // counts it neither twice nor never (`usage_summary`).
        self.journal.delete_task_retaining(task_id, |events| {
            super::usage_summary::rollup(task_id, events)
        })?;
        Ok(kept)
    }

    /// Whether another task of the journal keeps its checkpoints in this history.
    fn history_in_use(&self, name: &OsStr, task_id: &str) -> Result<bool, HarnessError> {
        let created = self.journal.task_creations()?;
        Ok(created
            .iter()
            .any(|e| e.task_id != task_id && history_name(e).as_deref() == Some(name)))
    }
}

/// The folder of the private history of a task, in `repos/`. Only the last
/// component of the journaled path is kept: it cannot lead anywhere else.
fn history_name(created: &Event) -> Option<OsString> {
    let git_dir = created.payload["gitDir"].as_str()?;
    Path::new(git_dir).file_name().map(OsStr::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::ScriptedEngine;
    use crate::harness::task::{folder_history, written_by_a_task, Written};
    use crate::harness::usage_summary;
    use crate::harness::{HarnessConfig, NullSink};
    use crate::permissions::{Decision, StaticApprover};
    use orcharness_kernel_git::Worktree;
    use serde_json::json;
    use std::process::Command;
    use std::sync::Arc;

    fn git(repo: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(output.status.success(), "{args:?}");
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    fn repo(dir: &Path) -> PathBuf {
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        repo
    }

    fn harness(dir: &Path) -> Harness {
        Harness::open(
            HarnessConfig::new(dir.join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap()
    }

    /// What is left of `task` in the data directory.
    fn traces(dir: &Path, task: &str) -> Vec<PathBuf> {
        let data = dir.join("data");
        [
            data.join("worktrees").join(task),
            data.join("repos").join(task),
            data.join("scratch").join(task),
            data.join("kernel-state").join(task),
            data.join("transcripts").join(format!("{task}.jsonl")),
        ]
        .into_iter()
        .filter(|path| path.exists())
        .collect()
    }

    #[test]
    fn a_deleted_task_leaves_nothing_and_its_repository_as_it_was() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let repo = repo(dir.path());
        let harness = harness(dir.path());
        let mut task = harness.create_task(&repo, "gone-1", "HEAD").unwrap();
        // A variable: the kernel's snapshot is one of the task's traces.
        let mut engine = ScriptedEngine::from_cells(&["kept = open('b.txt', 'w').write('b')"]);
        harness.run_turn(&mut task, "First", &mut engine).unwrap();
        harness.close_task(task).unwrap();
        assert!(dir
            .path()
            .join("data/kernel-state/gone-1/snapshot")
            .is_file());
        let reference = "refs/orcharness/checkpoints/gone-1";
        assert!(git(&repo, &["for-each-ref", reference]).contains(reference));

        harness.delete_task("gone-1").unwrap();

        assert_eq!(traces(dir.path(), "gone-1"), Vec::<PathBuf>::new());
        assert!(harness.journal().task_events("gone-1").unwrap().is_empty());
        assert_eq!(git(&repo, &["for-each-ref", reference]), "");
        assert_eq!(git(&repo, &["worktree", "list"]).lines().count(), 1);
        assert_eq!(git(&repo, &["status", "--porcelain"]), "");
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "a\n");
        // Asked again, it has nothing left to do.
        harness.delete_task("gone-1").unwrap();
    }

    #[test]
    fn a_folder_task_is_deleted_without_touching_the_folder() {
        if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
            || orcharness_kernel_python::find_python().is_none()
        {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        let harness = harness(dir.path());
        let task = harness.create_task_in_folder(&folder, "gone-2").unwrap();
        harness.close_task(task).unwrap();

        harness.delete_task("gone-2").unwrap();

        assert_eq!(traces(dir.path(), "gone-2"), Vec::<PathBuf>::new());
        assert_eq!(histories(dir.path()), 0);
        assert_eq!(std::fs::read_to_string(folder.join("a.txt")).unwrap(), "a");
    }

    /// A task could leave a `.git` of its making: deleting the sessions does not vouch for it.
    #[test]
    fn a_folder_stays_written_by_a_task_once_its_last_session_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("src")).unwrap();
        let folder = orcharness_kernel_platform::canonicalize(&folder).unwrap();
        let harness = harness(dir.path());
        let data = dir.path().join("data");
        let git_dir = folder_history(&data, &folder).unwrap();
        Worktree::in_place(&folder, &git_dir, "gone-5").unwrap();
        let payload = json!({ "repo": folder, "inPlace": true, "gitDir": git_dir });
        harness
            .record("gone-5", None, "task.created", payload)
            .unwrap();

        harness.delete_task("gone-5").unwrap();

        assert!(!git_dir.exists(), "the history goes with its last session");
        for path in [folder.clone(), folder.join("src")] {
            assert_eq!(written_by_a_task(&data, &path), Some(Written::Folder));
        }
    }

    /// A session without a project goes with its folder: nothing to remember.
    #[test]
    fn a_deleted_session_folder_leaves_no_mark() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let folder = data.join("sessions/gone-6");
        std::fs::create_dir_all(&folder).unwrap();
        let folder = orcharness_kernel_platform::canonicalize(&folder).unwrap();
        let harness = harness(dir.path());
        let git_dir = folder_history(&data, &folder).unwrap();
        Worktree::in_place(&folder, &git_dir, "gone-6").unwrap();
        let payload = json!({ "repo": folder, "inPlace": true, "gitDir": git_dir });
        harness
            .record("gone-6", None, "task.created", payload)
            .unwrap();

        harness.delete_task("gone-6").unwrap();

        assert!(!data.join("worked-folders").exists());
    }

    /// Folders left in `repos/`.
    fn histories(dir: &Path) -> usize {
        std::fs::read_dir(dir.join("data/repos")).map_or(0, Iterator::count)
    }

    /// A folder task as `create_task_in_folder` leaves it, without a kernel.
    fn folder_task(harness: &Harness, dir: &Path, folder: &Path, task: &str) -> Worktree {
        let git_dir = dir.join("data/repos/folder-0123456789abcdef");
        let worktree = Worktree::in_place(folder, &git_dir, task).unwrap();
        std::fs::write(folder.join(format!("{task}.txt")), task).unwrap();
        let scratch = harness.scratch(task).unwrap();
        worktree.checkpoint("turn 1", &scratch).unwrap();
        let payload = json!({ "repo": folder, "inPlace": true, "gitDir": git_dir });
        harness.record(task, None, "task.created", payload).unwrap();
        worktree
    }

    #[test]
    fn the_history_of_a_folder_goes_with_its_last_task() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("a.txt"), "a").unwrap();
        let harness = harness(dir.path());
        folder_task(&harness, dir.path(), &folder, "gone-4");
        let kept = folder_task(&harness, dir.path(), &folder, "kept-4");
        let history = dir.path().join("data/repos/folder-0123456789abcdef");
        let refs = || git(&history, &["for-each-ref", "refs/orcharness"]);
        assert!(refs().contains("gone-4") && refs().contains("kept-4"));

        harness.delete_task("gone-4").unwrap();

        assert!(!refs().contains("gone-4"), "{}", refs());
        assert!(refs().contains("kept-4"), "{}", refs());
        // The other task still works on the history they shared.
        kept.snapshot(&dir.path().join("kept.index")).unwrap();

        harness.delete_task("kept-4").unwrap();

        assert_eq!(histories(dir.path()), 0);
        assert_eq!(std::fs::read_to_string(folder.join("a.txt")).unwrap(), "a");
        assert!(folder.join("kept-4.txt").exists());
        assert!(!folder.join(".git").exists());
    }

    #[test]
    fn folder_tasks_can_be_deleted_after_their_project_folder_is_moved() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let folder = project.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let harness = harness(dir.path());
        folder_task(&harness, dir.path(), &folder, "gone");
        folder_task(&harness, dir.path(), &folder, "kept");
        let history = dir.path().join("data/repos/folder-0123456789abcdef");
        let apply_ref = "refs/orcharness/apply/gone/before";
        let plan_ref = "refs/orcharness/plans/gone/base";
        git(&history, &["update-ref", apply_ref, "HEAD"]);
        git(&history, &["update-ref", plan_ref, "HEAD"]);
        let refs = || {
            git(
                &history,
                &[
                    "--git-dir=.",
                    "--work-tree=.",
                    "for-each-ref",
                    "--format=%(refname)",
                    "refs/orcharness",
                ],
            )
        };
        let before = refs();
        assert!(before.contains("refs/orcharness/checkpoints/gone"));
        assert!(before.contains("refs/orcharness/checkpoints/kept"));
        assert!(before.contains(apply_ref) && before.contains(plan_ref));
        let moved = dir.path().join("moved");
        std::fs::rename(&project, &moved).unwrap();

        harness.delete_task("gone").unwrap();
        harness.delete_task("gone").unwrap();

        assert_eq!(refs().trim(), "refs/orcharness/checkpoints/kept");
        assert!(harness.journal().task_events("gone").unwrap().is_empty());
        assert!(!harness.journal().task_events("kept").unwrap().is_empty());

        harness.delete_task("kept").unwrap();

        assert_eq!(histories(dir.path()), 0);
        assert!(!project.exists());
        assert_eq!(
            std::fs::read_to_string(moved.join("folder/gone.txt")).unwrap(),
            "gone"
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("folder/kept.txt")).unwrap(),
            "kept"
        );
    }

    #[test]
    fn a_journaled_history_never_leads_out_of_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        let harness = harness(dir.path());
        harness
            .record(
                "gone-5",
                None,
                "task.created",
                json!({ "repo": outside, "inPlace": true, "gitDir": outside }),
            )
            .unwrap();

        harness.delete_task("gone-5").unwrap();

        assert!(outside.is_dir());
    }

    #[test]
    fn a_task_whose_repository_is_gone_can_still_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        let data = dir.path().join("data");
        std::fs::create_dir_all(data.join("worktrees/gone-3")).unwrap();
        harness
            .record(
                "gone-3",
                None,
                "task.created",
                json!({ "repo": dir.path().join("moved"), "inPlace": false }),
            )
            .unwrap();

        harness.delete_task("gone-3").unwrap();

        assert_eq!(traces(dir.path(), "gone-3"), Vec::<PathBuf>::new());
        assert!(harness.journal().task_events("gone-3").unwrap().is_empty());
    }

    /// What the usage page reads of the journal, all time, with a provider per engine.
    fn usage(harness: &Harness) -> usage_summary::Summary {
        let mut kinds = vec![usage_summary::USAGE, usage_summary::RETAINED];
        kinds.extend(usage_summary::STARTS);
        let events = harness
            .journal()
            .kinds_between(i64::MIN, i64::MAX, &kinds)
            .unwrap();
        usage_summary::summarize(&events, 0, i64::MAX, |engine| {
            engine.contains("claude").then(|| "claude".to_owned())
        })
    }

    fn worked(harness: &Harness, dir: &Path, task: &str, usd: f64) {
        let created = json!({ "repo": dir.join("moved"), "inPlace": false });
        harness.record(task, None, "task.created", created).unwrap();
        let started = json!({ "engine": "orcharness-claude", "consigne": "secret" });
        harness
            .record(task, Some(1), "turn.started", started)
            .unwrap();
        let model = json!({
            "model": "claude-opus-5-5", "input": 10, "cacheRead": 0, "cacheWrite": 0,
            "cacheWriteLong": 0, "output": 1, "usd": usd, "estimated": false,
        });
        let usage = json!({ "source": "engine", "engine": "orcharness-claude", "models": [model] });
        harness
            .record(task, Some(1), "budget.usage", usage)
            .unwrap();
    }

    #[test]
    fn the_usage_of_a_deleted_task_is_counted_as_before_and_once() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        worked(&harness, dir.path(), "gone-7", 0.25);
        worked(&harness, dir.path(), "kept-7", 0.5);
        worked(&harness, dir.path(), "stuck-7", 1.0);
        let intent = json!({ "from": "a", "to": "b" });
        harness
            .record("stuck-7", None, "task.apply_intent", intent)
            .unwrap();
        let empty = json!({ "repo": dir.path().join("moved"), "inPlace": false });
        harness
            .record("idle-7", None, "task.created", empty)
            .unwrap();
        let before = usage(&harness);
        assert_eq!(before.providers[0].tasks, 3);

        harness.delete_task("gone-7").unwrap();
        harness.delete_task("gone-7").unwrap();
        // A deletion refused changes nothing; a task without usage leaves no rollup.
        assert!(harness.delete_task("stuck-7").is_err());
        harness.delete_task("idle-7").unwrap();

        assert_eq!(usage(&harness), before);
        assert!(harness.journal().task_events("gone-7").unwrap().is_empty());
        assert_eq!(harness.journal().task_events("stuck-7").unwrap().len(), 4);
        let retained = harness
            .journal()
            .kinds_between(i64::MIN, i64::MAX, &[usage_summary::RETAINED])
            .unwrap();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].payload["deletedTask"], "gone-7");
        assert!(!retained[0].payload.to_string().contains("secret"));
    }

    #[test]
    fn a_task_held_by_a_retired_assembly_can_be_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        worked(&harness, dir.path(), "legacy-assembly", 0.1);
        harness
            .record("legacy-assembly", None, "plan.assembly_intent", json!({}))
            .unwrap();
        let events = harness.journal().task_events("legacy-assembly").unwrap();
        assert!(super::super::assembly_recovery::assembly_recovery_needed(
            &events
        ));

        harness.delete_task("legacy-assembly").unwrap();

        assert!(harness
            .journal()
            .task_events("legacy-assembly")
            .unwrap()
            .is_empty());
        assert!(traces(dir.path(), "legacy-assembly").is_empty());
    }

    #[test]
    fn a_task_id_cannot_reach_out_of_the_data_directory() {
        let dir = tempfile::tempdir().unwrap();
        let harness = harness(dir.path());
        assert!(harness.delete_task("../repo").is_err());
    }
}
