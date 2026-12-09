//! The rebase on real repositories: unhappy paths first, and the project's
//! HEAD, index, branches and working copy byte for byte the same around every
//! rebase.

use super::*;
use crate::engine::ScriptedEngine;
use crate::flags::Flags;
use crate::harness::{HarnessConfig, NullSink};
use crate::permissions::{Decision, StaticApprover};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

fn ready() -> bool {
    termorcharness_sandbox::testing::backend_or_skip().is_some()
        && termorcharness_kernel::find_python().is_some()
}

fn open(dir: &Path, on: bool) -> Harness {
    let data = dir.join("data");
    let mut config = HarnessConfig::new(data.clone());
    if on {
        config.flags = Flags::load(&data, None, &["changes.rebase".into()]).unwrap();
    }
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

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
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Ten numbered lines: hunks three lines apart merge cleanly but break the
/// context `git apply` needs.
fn lines(changed: &[(usize, &str)]) -> String {
    (1..=10)
        .map(|n| {
            let line = changed
                .iter()
                .find(|(at, _)| *at == n)
                .map_or_else(|| format!("line {n}"), |(_, text)| (*text).to_owned());
            line + "\n"
        })
        .collect()
}

fn project(dir: &Path) -> PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // The files are compared byte for byte, whatever the machine's git says
    // (Git for Windows sets it system-wide).
    git(&repo, &["config", "core.autocrlf", "false"]);
    std::fs::write(repo.join("a.txt"), lines(&[])).unwrap();
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    std::fs::write(repo.join("img.bin"), [0u8, 1, 2, 3]).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    repo
}

/// A commit of the project on its branch: `None` deletes the file.
fn commit(repo: &Path, files: &[(&str, Option<&[u8]>)]) -> String {
    for (path, bytes) in files {
        match bytes {
            Some(bytes) => std::fs::write(repo.join(path), bytes).unwrap(),
            None => std::fs::remove_file(repo.join(path)).unwrap(),
        }
    }
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "project moved"]);
    git(repo, &["rev-parse", "HEAD"])
}

/// Every byte of the project's HEAD, index, refs and working copy.
fn project_state(repo: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>, skip_git: bool) {
        let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().collect();
        entries.sort_by_key(|e| e.path());
        for entry in entries {
            let path = entry.path();
            if skip_git && path.file_name().is_some_and(|n| n == ".git") {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out, skip_git);
            } else {
                let name = path.strip_prefix(root).unwrap().display().to_string();
                out.push((name, std::fs::read(&path).unwrap()));
            }
        }
    }
    let mut state = Vec::new();
    walk(repo, repo, &mut state, true);
    let git_dir = repo.join(".git");
    for file in ["HEAD", "index", "packed-refs"] {
        if let Ok(bytes) = std::fs::read(git_dir.join(file)) {
            state.push((format!(".git/{file}"), bytes));
        }
    }
    walk(&git_dir, &git_dir.join("refs/heads"), &mut state, false);
    state
}

fn kinds(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    harness
        .journal()
        .task_events(task)
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

fn turn(harness: &Harness, task: &mut Task, cell: &str) {
    let mut engine = ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(task, "turn", &mut engine).unwrap();
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_default()
}

/// A task whose first turn changed line 3 of `a.txt` and added `c.txt`.
fn started(harness: &Harness, repo: &Path, id: &str) -> Task {
    let mut task = harness.create_task(repo, id, "HEAD").unwrap();
    let a = lines(&[(3, "task 3")]);
    turn(
        harness,
        &mut task,
        &format!("open('a.txt', 'w', newline='').write({a:?})\nopen('c.txt', 'w', newline='').write('c\\n')"),
    );
    task
}

#[test]
fn with_the_flag_off_a_rebase_is_refused_and_nothing_is_journaled() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), false);
    let mut task = harness.create_task(&repo, "off-1", "HEAD").unwrap();
    commit(&repo, &[("b.txt", Some(b"moved\n"))]);
    let before = harness.journal().task_events("off-1").unwrap().len();

    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("changes.rebase"), "{error}");
    let closed = harness.rebase_task("off-1", true).unwrap_err();
    assert!(closed.to_string().contains("changes.rebase"), "{closed}");
    assert_eq!(
        harness.journal().task_events("off-1").unwrap().len(),
        before
    );
    harness.close_task(task).unwrap();
}

/// A task that ran on an engine on standby in this build (`standby_engines`) never
/// reopens: a restore, a rebase or a plain reopen of it is refused before anything is
/// journaled.
#[test]
fn a_task_of_an_engine_on_standby_is_neither_restored_nor_rebased() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let task = started(&harness, &repo, "standby-1");
    harness.close_task(task).unwrap();
    // Worked in place: its rebase would journal `task.rebase_refused` were it checked first.
    let folder = dir.path().join("notes");
    std::fs::create_dir_all(&folder).unwrap();
    let task = harness.create_task_in_folder(&folder, "standby-2").unwrap();
    harness.close_task(task).unwrap();
    for id in ["standby-1", "standby-2"] {
        harness
            .journal()
            .append(id, Some(1), "engine.agy.usage", json!({}))
            .unwrap();
    }
    drop(harness);
    let data = dir.path().join("data");
    let mut config = HarnessConfig::new(data.clone());
    config.flags = Flags::load(&data, None, &["changes.rebase".into()]).unwrap();
    config.standby_engines = &[("agy", "Antigravity")];
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let before = harness.journal().task_events("standby-1").unwrap().len();
    let in_place = harness.journal().task_events("standby-2").unwrap().len();
    let refusals = [
        harness.restore_task("standby-1", "base").unwrap_err(),
        harness.rebase_task("standby-1", false).unwrap_err(),
        harness.reopen_task("standby-1").err().unwrap(),
        harness.rebase_task("standby-2", false).unwrap_err(),
    ];
    for refused in refusals {
        let refused = refused.to_string();
        assert!(
            refused.contains("Antigravity (agy), en veille")
                && refused.contains("nouvelle session"),
            "{refused}"
        );
    }
    assert_eq!(
        harness.journal().task_events("standby-1").unwrap().len(),
        before,
        "rien de journalisé"
    );
    assert_eq!(
        harness.journal().task_events("standby-2").unwrap().len(),
        in_place,
        "rien de journalisé pour la tâche sur place"
    );
}

#[test]
fn interrupted_application_blocks_rebase_and_restore_until_reconciled() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "pending-1");
    let from = task.worktree.base.clone();
    let to = git(&repo, &["rev-parse", &task.worktree.checkpoint_ref]);
    let images = termorcharness_git::prepare_apply(&repo, &from, &to).unwrap();
    harness
        .record(
            "pending-1",
            None,
            "task.apply_intent",
            json!({"from":from,"to":to,"images":images}),
        )
        .unwrap();
    commit(&repo, &[("b.txt", Some(b"moved\n"))]);
    let worktree = task.worktree.path.clone();
    let before = read(&worktree.join("a.txt"));
    let checkpoint = git(&repo, &["rev-parse", &task.worktree.checkpoint_ref]);
    assert!(harness
        .rebase_checkpoint(&mut task, false)
        .unwrap_err()
        .to_string()
        .contains("application interrompue"));
    assert!(harness
        .restore_checkpoint(&mut task, "base")
        .unwrap_err()
        .to_string()
        .contains("application interrompue"));
    assert_eq!(read(&worktree.join("a.txt")), before);
    assert_eq!(
        git(&repo, &["rev-parse", &task.worktree.checkpoint_ref]),
        checkpoint
    );
    harness.close_task(task).unwrap();
    assert!(harness
        .rebase_task("pending-1", false)
        .unwrap_err()
        .to_string()
        .contains("application interrompue"));
    assert!(harness
        .restore_task("pending-1", "base")
        .unwrap_err()
        .to_string()
        .contains("application interrompue"));
    assert!(kinds(&harness, "pending-1", "task.rebased").is_empty());
    assert!(kinds(&harness, "pending-1", "checkpoint.restored").is_empty());
}

#[test]
fn a_rebase_is_refused_during_a_turn() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = harness.create_task(&repo, "busy-1", "HEAD").unwrap();
    commit(&repo, &[("b.txt", Some(b"moved\n"))]);
    harness
        .record(
            "busy-1",
            Some(1),
            "turn.started",
            json!({ "consigne": "x" }),
        )
        .unwrap();
    let state = project_state(&repo);

    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(matches!(error, HarnessError::TurnRunning(1)), "{error}");
    harness.close_task(task).unwrap();
    let closed = harness.rebase_task("busy-1", false).unwrap_err();
    assert!(matches!(closed, HarnessError::TurnRunning(1)), "{closed}");
    assert!(kinds(&harness, "busy-1", "task.rebased").is_empty());
    assert!(
        kinds(&harness, "busy-1", "turn.interrupted").is_empty(),
        "not reopened"
    );
    assert_eq!(project_state(&repo), state);
}

#[test]
fn a_folder_worked_in_place_or_a_session_without_project_is_refused_with_its_reason() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let harness = open(dir.path(), true);
    let folder = dir.path().join("notes");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("n.txt"), "n\n").unwrap();
    let mut task = harness.create_task_in_folder(&folder, "folder-1").unwrap();
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("sur place"), "{error}");
    harness.close_task(task).unwrap();
    let refused = kinds(&harness, "folder-1", "task.rebase_refused");
    assert_eq!(refused.len(), 1);
    assert!(refused[0]["reason"].as_str().unwrap().contains("sur place"));

    let data = dir.path().join("data");
    let own = crate::harness::placement::session_folder(&data, "alone-1").unwrap();
    let mut task = harness.create_task_in_folder(&own, "alone-1").unwrap();
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("sans projet"), "{error}");
    harness.close_task(task).unwrap();
    let error = harness.rebase_task("absent-1", false).unwrap_err();
    assert!(error.to_string().contains("absente"), "{error}");
}

#[test]
fn a_task_already_on_the_project_s_commit_has_nothing_to_do() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "same-1");
    let state = project_state(&repo);
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("rien à faire"), "{error}");
    assert_eq!(kinds(&harness, "same-1", "task.rebase_refused").len(), 1);
    assert!(kinds(&harness, "same-1", "task.rebased").is_empty());
    assert_eq!(project_state(&repo), state);
    harness.close_task(task).unwrap();
}

#[test]
fn a_clean_rebase_on_other_files_moves_the_base_for_every_reader() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let task = started(&harness, &repo, "clean-1");
    let old = task.worktree.base.clone();
    let wt = task.worktree.path.clone();
    harness.close_task(task).unwrap();
    let head = commit(&repo, &[("b.txt", Some(b"moved\n")), ("img.bin", None)]);
    // Uncommitted in the project: irrelevant to the rebase, said in its result.
    std::fs::write(repo.join("scratch.txt"), "mine\n").unwrap();
    let state = project_state(&repo);

    let rebased = harness.rebase_task("clean-1", false).unwrap();
    assert_eq!(project_state(&repo), state, "the project was written");
    assert_eq!(
        (rebased.old_base.as_str(), rebased.new_base.as_str()),
        (old.as_str(), head.as_str())
    );
    assert!(rebased.conflicts.is_empty());
    assert_eq!(rebased.project_dirty, ["scratch.txt"]);
    assert_eq!(read(&wt.join("b.txt")), b"moved\n");
    assert!(!wt.join("img.bin").exists());
    assert_eq!(read(&wt.join("a.txt")), lines(&[(3, "task 3")]).as_bytes());
    let mut changed: Vec<&str> = rebased.changes.iter().map(|c| c.path.as_str()).collect();
    changed.sort_unstable();
    assert_eq!(
        changed,
        ["a.txt", "c.txt"],
        "only the task's own changes are left"
    );
    let journaled = kinds(&harness, "clean-1", "task.rebased");
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["oldBase"], old.as_str());
    assert_eq!(journaled[0]["newBase"], head.as_str());
    assert_eq!(journaled[0]["backup"], rebased.backup.as_str());
    assert_eq!(journaled[0]["commit"], rebased.commit.as_str());
    assert_eq!(journaled[0]["conflicted"], false);
    assert_eq!(journaled[0]["projectDirtyCount"], 1);

    // Every reader counts from the new base: the journal, a reopened task, a fork.
    let events = harness.journal().task_events("clean-1").unwrap();
    assert_eq!(task_base(&events).as_deref(), Some(head.as_str()));
    let Reopened { mut task, recap } = harness.reopen_task("clean-1").unwrap();
    assert_eq!(task.worktree.base, head);
    assert!(!recap.is_empty());
    turn(
        &harness,
        &mut task,
        "open('d.txt', 'w', newline='').write('d\\n')",
    );
    let last = kinds(&harness, "clean-1", "checkpoint.created");
    let mut since: Vec<&str> = last.last().unwrap()["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    since.sort_unstable();
    assert_eq!(since, ["a.txt", "c.txt", "d.txt"]);
    harness.close_task(task).unwrap();
    let forked = harness
        .fork_task("clean-1", &rebased.commit, "clean-fork-1")
        .unwrap();
    assert_eq!(forked.task.worktree.base, head);
    harness.close_task(forked.task).unwrap();

    std::fs::remove_file(repo.join("scratch.txt")).unwrap();
    let applied = harness.apply_changes("clean-1").unwrap();
    assert_eq!(
        read(&repo.join("a.txt")),
        lines(&[(3, "task 3")]).as_bytes()
    );
    assert_eq!(
        read(&repo.join("b.txt")),
        b"moved\n",
        "the project's change stays"
    );
    assert!(!repo.join("img.bin").exists());
    assert_eq!(applied.files.len(), 3);
}

#[test]
fn hunks_of_the_same_file_merge_and_apply_succeeds_where_it_was_refused() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "hunks-1");
    let head = commit(
        &repo,
        &[("a.txt", Some(lines(&[(6, "project 6")]).as_bytes()))],
    );
    let refused = harness.apply_changes("hunks-1").unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("changed since the task started"),
        "{refused}"
    );
    let state = project_state(&repo);

    let rebased = harness.rebase_checkpoint(&mut task, false).unwrap();
    assert_eq!(project_state(&repo), state);
    assert_eq!(rebased.new_base, head);
    assert_eq!(task.worktree.base, head);
    let both = lines(&[(3, "task 3"), (6, "project 6")]);
    assert_eq!(read(&task.worktree.path.join("a.txt")), both.as_bytes());
    // The engine hears of it with its next message.
    assert!(task
        .note
        .as_deref()
        .unwrap()
        .contains("replayed the task's changes"));
    harness.close_task(task).unwrap();

    harness.apply_changes("hunks-1").unwrap();
    assert_eq!(read(&repo.join("a.txt")), both.as_bytes());
    assert_eq!(read(&repo.join("c.txt")), b"c\n");
}

#[test]
fn a_conflict_changes_nothing_and_names_its_paths() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "conflict-1");
    std::fs::write(task.worktree.path.join("between.txt"), "user\n").unwrap();
    commit(
        &repo,
        &[("a.txt", Some(lines(&[(3, "project 3")]).as_bytes()))],
    );
    let wt = task.worktree.path.clone();
    let reference = task.worktree.checkpoint_ref.clone();
    let checkpoint = git(&repo, &["rev-parse", &reference]);
    let files = (
        read(&wt.join("a.txt")),
        read(&wt.join("c.txt")),
        read(&wt.join("between.txt")),
    );
    let checkpoints = kinds(&harness, "conflict-1", "checkpoint.created").len();
    let base = task.worktree.base.clone();
    let state = project_state(&repo);

    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("a.txt") && message.contains("--with-conflicts"),
        "{message}"
    );
    assert_eq!(project_state(&repo), state);
    assert_eq!(git(&repo, &["rev-parse", &reference]), checkpoint);
    assert_eq!(
        (
            read(&wt.join("a.txt")),
            read(&wt.join("c.txt")),
            read(&wt.join("between.txt"))
        ),
        files
    );
    assert_eq!(
        kinds(&harness, "conflict-1", "checkpoint.created").len(),
        checkpoints
    );
    assert_eq!(task.worktree.base, base);
    let events = harness.journal().task_events("conflict-1").unwrap();
    assert_eq!(task_base(&events).as_deref(), Some(base.as_str()));
    let refused = kinds(&harness, "conflict-1", "task.rebase_refused");
    assert_eq!(refused[0]["conflicts"], json!(["a.txt"]));
    assert!(kinds(&harness, "conflict-1", "task.rebased").is_empty());
    harness.close_task(task).unwrap();
}

#[test]
fn conflicts_laid_out_block_apply_until_a_turn_resolves_them() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "marked-1");
    let old = task.worktree.base.clone();
    let head = commit(
        &repo,
        &[("a.txt", Some(lines(&[(3, "project 3")]).as_bytes()))],
    );
    let state = project_state(&repo);

    let rebased = harness.rebase_checkpoint(&mut task, true).unwrap();
    assert_eq!(project_state(&repo), state);
    assert_eq!(rebased.conflicts, ["a.txt"]);
    let text = String::from_utf8(read(&task.worktree.path.join("a.txt"))).unwrap();
    assert!(text.contains(&format!("<<<<<<< {head}")), "{text}");
    assert!(text.contains("task 3") && text.contains("project 3"));
    let journaled = kinds(&harness, "marked-1", "task.rebased");
    assert_eq!(journaled[0]["conflicted"], true);
    assert_eq!(journaled[0]["conflicts"], json!(["a.txt"]));
    assert_eq!(task.worktree.base, head);
    assert!(task.note.as_deref().unwrap().contains("conflict markers"));

    let refused = harness.apply_changes("marked-1").unwrap_err();
    assert!(
        refused.to_string().contains("conflits non résolus"),
        "{refused}"
    );
    // A turn that leaves the markers: still refused.
    turn(
        &harness,
        &mut task,
        "open('other.txt', 'w', newline='').write('o\\n')",
    );
    let refused = harness.apply_changes("marked-1").unwrap_err();
    assert!(refused.to_string().contains("a.txt"), "{refused}");
    // A turn that resolves them: the next checkpoint clears the state.
    let resolved = lines(&[(3, "both 3")]);
    turn(
        &harness,
        &mut task,
        &format!("open('a.txt', 'w', newline='').write({resolved:?})"),
    );
    harness.close_task(task).unwrap();
    harness.apply_changes("marked-1").unwrap();
    assert_eq!(read(&repo.join("a.txt")), resolved.as_bytes());
    assert_ne!(old, head);
}

#[test]
fn restoring_the_backup_undoes_the_rebase_tree_and_base() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "undo-1");
    let old = task.worktree.base.clone();
    let wt = task.worktree.path.clone();
    let tree = |commit: &str| git(&repo, &["rev-parse", &format!("{commit}^{{tree}}")]);
    let before = git(&repo, &["rev-parse", &task.worktree.checkpoint_ref]);
    commit(
        &repo,
        &[("a.txt", Some(lines(&[(3, "project 3")]).as_bytes()))],
    );

    let rebased = harness.rebase_checkpoint(&mut task, true).unwrap();
    assert_eq!(tree(&rebased.backup), tree(&before));
    let restored = harness
        .restore_checkpoint(&mut task, &rebased.backup)
        .unwrap();
    assert_eq!(task.worktree.base, old);
    let now = git(&repo, &["rev-parse", &task.worktree.checkpoint_ref]);
    assert_eq!(tree(&now), tree(&before), "the exact previous tree");
    assert_eq!(read(&wt.join("a.txt")), lines(&[(3, "task 3")]).as_bytes());
    let mut changed: Vec<&str> = restored.changes.iter().map(|c| c.path.as_str()).collect();
    changed.sort_unstable();
    assert_eq!(changed, ["a.txt", "c.txt"], "counted from the old base");
    let journaled = kinds(&harness, "undo-1", "checkpoint.restored");
    assert_eq!(journaled[0]["base"], old.as_str());
    let events = harness.journal().task_events("undo-1").unwrap();
    assert_eq!(task_base(&events).as_deref(), Some(old.as_str()));
    harness.close_task(task).unwrap();
    // No conflicted state any more; apply is refused for the old reason.
    let refused = harness.apply_changes("undo-1").unwrap_err().to_string();
    assert!(
        refused.contains("changed since the task started"),
        "{refused}"
    );
}

#[test]
fn a_file_deleted_on_one_side_and_changed_on_the_other_is_a_conflict() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "deleted-1");
    commit(&repo, &[("a.txt", None)]);
    let state = project_state(&repo);
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("a.txt"), "{error}");
    assert_eq!(project_state(&repo), state);

    let rebased = harness.rebase_checkpoint(&mut task, true).unwrap();
    assert_eq!(rebased.conflicts, ["a.txt"]);
    assert_eq!(project_state(&repo), state);
    harness.close_task(task).unwrap();
}

#[test]
fn a_file_added_on_both_sides_conflicts_unless_it_is_the_same() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "added-1");
    std::fs::write(task.worktree.path.join("same.txt"), "same\n").unwrap();
    commit(
        &repo,
        &[
            ("c.txt", Some(b"project c\n")),
            ("same.txt", Some(b"same\n")),
        ],
    );
    let state = project_state(&repo);
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    let message = error.to_string();
    assert!(
        message.contains("c.txt") && !message.contains("same.txt"),
        "{message}"
    );
    assert_eq!(project_state(&repo), state);
    harness.close_task(task).unwrap();
}

#[test]
fn a_binary_conflict_keeps_the_project_s_version_and_blocks_apply_until_a_new_checkpoint() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = harness.create_task(&repo, "binary-1", "HEAD").unwrap();
    turn(
        &harness,
        &mut task,
        "open('img.bin', 'wb').write(bytes([0, 9, 9]))",
    );
    commit(&repo, &[("img.bin", Some(&[0u8, 7, 7]))]);
    let state = project_state(&repo);
    let error = harness.rebase_checkpoint(&mut task, false).unwrap_err();
    assert!(error.to_string().contains("img.bin"), "{error}");

    let rebased = harness.rebase_checkpoint(&mut task, true).unwrap();
    assert_eq!(project_state(&repo), state);
    assert_eq!(rebased.conflicts, ["img.bin"]);
    assert_eq!(read(&task.worktree.path.join("img.bin")), [0u8, 7, 7]);
    let refused = harness.apply_changes("binary-1").unwrap_err();
    assert!(refused.to_string().contains("img.bin"), "{refused}");
    // No marker to look for in a binary file: a new checkpoint is the resolution.
    turn(
        &harness,
        &mut task,
        "open('img.bin', 'wb').write(bytes([0, 9, 7]))",
    );
    harness.close_task(task).unwrap();
    harness.apply_changes("binary-1").unwrap();
    assert_eq!(read(&repo.join("img.bin")), [0u8, 9, 7]);
}

// Publish after a rebase (flags `changes.rebase` and `changes.publish` together):
// publish reads the same current base and the same unresolved state as apply.

fn open_with_publish(dir: &Path) -> Harness {
    let data = dir.join("data");
    let mut config = HarnessConfig::new(data.clone());
    config.flags = Flags::load(
        &data,
        None,
        &["changes.rebase".into(), "changes.publish".into()],
    )
    .unwrap();
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

/// A local bare repository as `origin`, and an identity that never signs.
fn with_origin(dir: &Path, repo: &Path) -> PathBuf {
    for (key, value) in [
        ("user.name", "t"),
        ("user.email", "t@t"),
        ("commit.gpgsign", "false"),
        ("push.gpgsign", "false"),
    ] {
        git(repo, &["config", key, value]);
    }
    let bare = dir.join("origin.git");
    git(dir, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(repo, &["push", "-q", "origin", "main"]);
    bare
}

fn publish(harness: &Harness, task: &str) -> Result<crate::harness::Published, HarnessError> {
    let tools = crate::harness::PublishTools {
        gh: crate::harness::publish::GhProgram::Absent,
        timeout: std::time::Duration::from_secs(30),
    };
    harness.publish_changes_with(task, &Default::default(), &tools)
}

#[test]
fn a_rebased_task_publishes_one_commit_on_its_new_base() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open_with_publish(dir.path());
    let task = started(&harness, &repo, "pub-clean-1");
    let old = task.worktree.base.clone();
    harness.close_task(task).unwrap();
    let head = commit(&repo, &[("b.txt", Some(b"moved\n")), ("img.bin", None)]);
    let bare = with_origin(dir.path(), &repo);
    let rebased = harness.rebase_task("pub-clean-1", false).unwrap();

    let published = publish(&harness, "pub-clean-1").unwrap();
    assert_ne!(old, head);
    assert_eq!(published.base, head);
    assert_eq!(published.checkpoint, rebased.commit);
    assert_eq!(
        git(
            &repo,
            &["rev-list", "--parents", "-n", "1", &published.commit]
        ),
        format!("{} {head}", published.commit),
        "exactly one parent, the new base"
    );
    assert_eq!(
        git(
            &repo,
            &["rev-parse", &format!("{}^{{tree}}", published.commit)]
        ),
        git(
            &repo,
            &["rev-parse", &format!("{}^{{tree}}", rebased.commit)]
        )
    );
    let mut files = published.files.clone();
    files.sort();
    assert_eq!(
        files,
        ["a.txt", "c.txt"],
        "the project's own move is not in it"
    );
    assert_eq!(
        git(
            &bare,
            &["rev-parse", "refs/heads/termorcharness/pub-clean-1"]
        ),
        published.commit
    );
}

#[test]
fn publish_refuses_an_unresolved_rebase_as_apply_does() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open_with_publish(dir.path());
    let mut task = started(&harness, &repo, "pub-marked-1");
    let head = commit(
        &repo,
        &[("a.txt", Some(lines(&[(3, "project 3")]).as_bytes()))],
    );
    let bare = with_origin(dir.path(), &repo);
    harness.rebase_checkpoint(&mut task, true).unwrap();

    let applied = harness
        .apply_changes("pub-marked-1")
        .unwrap_err()
        .to_string();
    let refused = match publish(&harness, "pub-marked-1") {
        Err(HarnessError::Publish(reason)) => reason,
        other => panic!("expected a refusal, got {other:?}"),
    };
    assert!(refused.contains("conflits non résolus"), "{refused}");
    assert!(refused.contains("a.txt"), "{refused}");
    assert!(applied.contains(&refused), "{applied} / {refused}");
    let journaled = kinds(&harness, "pub-marked-1", "task.publish_refused");
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["reason"], refused.as_str());
    assert!(git(&bare, &["for-each-ref", "refs/heads/termorcharness"]).is_empty());
    assert!(git(&repo, &["for-each-ref", "refs/heads/termorcharness"]).is_empty());

    // A turn that resolves the markers: published on the new base.
    let resolved = lines(&[(3, "both 3")]);
    turn(
        &harness,
        &mut task,
        &format!("open('a.txt', 'w', newline='').write({resolved:?})"),
    );
    harness.close_task(task).unwrap();
    let published = publish(&harness, "pub-marked-1").unwrap();
    assert_eq!(published.base, head);
    assert_eq!(
        git(&repo, &["show", &format!("{}:a.txt", published.commit)]),
        resolved.trim_end()
    );
}

/// The `termorcharness.grep` index of an open task: built for its base when it opens,
/// built again for the new base after a rebase, and for the old one after a
/// restore that goes back across the rebase.
#[test]
fn the_search_index_of_an_open_task_follows_its_base() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let data = dir.path().join("data");
    let mut config = HarnessConfig::new(data.clone());
    config.flags = Flags::load(
        &data,
        None,
        &["changes.rebase".into(), "search.index".into()],
    )
    .unwrap();
    let harness = Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap();
    let mut task = started(&harness, &repo, "index-1");
    let indexed = |task: &Task| -> Vec<String> {
        match task
            .search()
            .and_then(|s| s.wait_for_index(std::time::Duration::from_secs(30)))
        {
            Some(termorcharness_search::index::Status::Ready(index)) => index.files.clone(),
            other => panic!("index not ready: {}", other.is_some()),
        }
    };
    assert!(!indexed(&task).contains(&"d.txt".to_owned()));
    commit(&repo, &[("d.txt", Some(b"d\n"))]);

    let rebased = harness.rebase_checkpoint(&mut task, false).unwrap();
    assert!(
        indexed(&task).contains(&"d.txt".to_owned()),
        "the index is the new base's"
    );
    harness
        .restore_checkpoint(&mut task, &rebased.backup)
        .unwrap();
    assert!(
        !indexed(&task).contains(&"d.txt".to_owned()),
        "back on the old base, its index again"
    );
    harness.close_task(task).unwrap();
}

/// The kernel's saved variables describe files the rebase moved: they are removed, and
/// the task reopened after it gets none back.
#[test]
fn a_rebase_removes_the_saved_kernel_variables() {
    if !ready() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let repo = project(dir.path());
    let harness = open(dir.path(), true);
    let mut task = started(&harness, &repo, "vars-1");
    turn(&harness, &mut task, "x = 41");
    harness.close_task(task).unwrap();
    let snapshot = dir.path().join("data/kernel-state/vars-1/snapshot");
    assert!(snapshot.is_file());
    commit(&repo, &[("b.txt", Some(b"moved\n"))]);

    harness.rebase_task("vars-1", false).unwrap();
    assert!(!snapshot.exists());
    let mut task = harness.reopen_task("vars-1").unwrap().task;
    let (output, _) = harness
        .run_code(&mut task, "t-1", "'x' in globals()", None, None)
        .unwrap();
    assert_eq!(output["value"], "False");
    assert!(output.get("variablesRestored").is_none());
    harness.close_task(task).unwrap();
}
