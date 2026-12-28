//! Back to a checkpoint, and a new task forked from one (DEV-ESC-48): real
//! git, real kernel, and the user's repository left as it was.
use crate::support::{git, python, repo, tempdir};
use orcharness_kernel::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use orcharness_kernel::harness::placement::session_folder;
use orcharness_kernel::harness::{Forked, Identity};
use orcharness_kernel::permissions::{Decision, StaticApprover};
use orcharness_kernel::{Harness, HarnessConfig, HarnessError, NullSink, Task};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;

/// Plays its cells and keeps the message of each turn as the engine got it.
pub(crate) struct Listening(ScriptedEngine, pub(crate) Vec<String>);

impl Listening {
    pub(crate) fn cells(cells: &[&str]) -> Self {
        Self(ScriptedEngine::from_cells(cells), Vec::new())
    }
}

impl Engine for Listening {
    fn name(&self) -> &str {
        "listening"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.1.push(consigne.to_owned());
        self.0.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        self.0.next(last)
    }
}

fn open(dir: &Path) -> Harness {
    Harness::open(
        HarnessConfig::new(dir.join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

fn turn(harness: &Harness, task: &mut Task, consigne: &str, cell: &str) {
    let mut engine = ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(task, consigne, &mut engine).unwrap();
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn events(harness: &Harness, task: &str, kind: &str) -> Vec<Value> {
    let events = harness.journal().task_events(task).unwrap();
    events
        .into_iter()
        .filter(|e| e.kind == kind)
        .map(|e| e.payload)
        .collect()
}

/// What the user has of the repository: its HEAD, its index, its working copy.
fn user_state(repo: &Path) -> (String, String, String, String) {
    (
        git(repo, &["rev-parse", "HEAD"]),
        git(repo, &["status", "--porcelain", "--untracked-files=all"]),
        git(repo, &["ls-files", "--stage"]),
        read(&repo.join("data.csv")).unwrap(),
    )
}

#[test]
fn a_worktree_goes_back_to_a_checkpoint_and_the_backup_undoes_it() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let before = user_state(&repo);
    let harness = open(dir.path());
    let mut task = harness.create_task(&repo, "back-1", "HEAD").unwrap();
    turn(&harness, &mut task, "Un", "open('a.txt', 'w').write('1')");
    let cell = "open('a.txt', 'w').write('2')\nopen('b.txt', 'w').write('b')\nkept = 42";
    turn(&harness, &mut task, "Deux", cell);
    // Written by the user between two turns: the backup keeps it.
    let wt = task.worktree.path.clone();
    std::fs::write(wt.join("c.txt"), "c").unwrap();

    let restored = harness.restore_checkpoint(&mut task, "1").unwrap();
    assert_eq!(restored.turn, Some(1));
    assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("1"));
    assert!(!wt.join("b.txt").exists());
    assert!(!wt.join("c.txt").exists());
    let journaled = events(&harness, "back-1", "checkpoint.restored");
    assert_eq!(journaled.len(), 1);
    assert_eq!(journaled[0]["backup"], restored.backup.as_str());
    assert_eq!(journaled[0]["target"], restored.target.as_str());
    assert_eq!(journaled[0]["kernelRestarted"], true);

    // The next turn: a new kernel, and the engine reads why first.
    let mut engine = Listening::cells(&["print('kept' in globals())"]);
    harness.run_turn(&mut task, "Trois", &mut engine).unwrap();
    assert!(engine.1[0].contains("restored the task folder to the checkpoint of turn 1"));
    assert!(engine.1[0].ends_with("Trois"));
    let output = events(&harness, "back-1", "kernel.output");
    assert_eq!(
        output.last().unwrap()["text"].as_str().unwrap().trim(),
        "False"
    );
    // Its checkpoint starts from the restored folder: nothing of turn 2 in it.
    let checkpoint = events(&harness, "back-1", "checkpoint.created");
    let changes = &checkpoint.last().unwrap()["changes"];
    assert_eq!(changes, &json!([{ "status": "A", "path": "a.txt" }]));

    // Going back to the backup gives the folder as it was before.
    harness
        .restore_checkpoint(&mut task, &restored.backup)
        .unwrap();
    assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("2"));
    assert_eq!(read(&wt.join("b.txt")).as_deref(), Some("b"));
    assert_eq!(read(&wt.join("c.txt")).as_deref(), Some("c"));
    // And `base`, the start of the task.
    harness.restore_checkpoint(&mut task, "base").unwrap();
    assert!(!wt.join("a.txt").exists());
    harness.close_task(task).unwrap();

    assert_eq!(
        user_state(&repo),
        before,
        "the user's repository did not move"
    );
    assert_checked(&harness, "back-1");
}

/// `journal check` finds no error in the task.
fn assert_checked(harness: &Harness, task: &str) {
    use orcharness_kernel::analysis::{analyze, Severity};
    let report = analyze(&harness.journal().task_events(task).unwrap());
    let errors: Vec<_> = report
        .findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .collect();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn nothing_goes_back_during_a_turn_nor_to_an_unknown_checkpoint() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    let harness = open(dir.path());
    let mut task = harness.create_task(&repo, "busy-1", "HEAD").unwrap();
    turn(&harness, &mut task, "Un", "open('a.txt', 'w').write('1')");
    let wt = task.worktree.path.clone();
    std::fs::write(wt.join("a.txt"), "à moi").unwrap();

    for unknown in ["7", "zzz", "abc", "deadbeef00"] {
        let error = harness.restore_checkpoint(&mut task, unknown).unwrap_err();
        assert!(
            matches!(error, HarnessError::UnknownCheckpoint(_)),
            "{error}"
        );
        assert!(
            error.to_string().contains("turns that have one: 1"),
            "{error}"
        );
    }
    let refused = harness.fork_task("busy-1", "7", "busy-2").err();
    assert!(matches!(refused, Some(HarnessError::UnknownCheckpoint(_))));
    assert!(harness.journal().task_events("busy-2").unwrap().is_empty());

    // Another process runs turn 2 of this task: its journal says so.
    harness
        .journal()
        .append(
            "busy-1",
            Some(2),
            "turn.started",
            json!({ "consigne": "Deux" }),
        )
        .unwrap();
    let error = harness.restore_checkpoint(&mut task, "1").unwrap_err();
    assert!(matches!(error, HarnessError::TurnRunning(2)), "{error}");
    harness.close_task(task).unwrap();
    let error = harness.restore_task("busy-1", "1").unwrap_err();
    assert!(matches!(error, HarnessError::TurnRunning(2)), "{error}");
    // Reopening was not attempted: the running turn is not closed as interrupted.
    assert!(events(&harness, "busy-1", "turn.interrupted").is_empty());
    assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("à moi"));
    assert!(events(&harness, "busy-1", "checkpoint.restored").is_empty());

    // A fork only reads the history: it may start while the source runs.
    let Forked { task, .. } = harness.fork_task("busy-1", "1", "busy-3").unwrap();
    assert_eq!(
        read(&task.worktree.path.join("a.txt")).as_deref(),
        Some("1")
    );
    harness.close_task(task).unwrap();
}

#[test]
fn a_fork_starts_from_a_checkpoint_with_a_recap_and_leaves_its_source_alone() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let repo = repo(dir.path());
    std::fs::write(repo.join(".env"), "A=1\n").unwrap();
    git(&repo, &["add", ".env"]);
    git(&repo, &["commit", "-q", "-m", "env"]);
    let before = user_state(&repo);
    let harness = open(dir.path());
    // Who it runs as goes to the fork: its account and its provider instance.
    let identity = Identity {
        account: Some("travail-1".into()),
        instance: Some("claude-travail-1".into()),
        engine: None,
    };
    let mode = orcharness_kernel::permissions::PermissionMode::default();
    let mut source = harness
        .create_task_as(&repo, "src-1", "HEAD", mode, identity)
        .unwrap();
    // Reads a secret file: the source is tainted from turn 1 on.
    let cell = "len(open('.env').read())\nopen('a.txt', 'w').write('a')";
    turn(&harness, &mut source, "Écris a", cell);
    turn(
        &harness,
        &mut source,
        "Écris b",
        "open('b.txt', 'w').write('b')",
    );
    assert!(!source.taint().is_empty());

    let Forked { mut task, recap } = harness.fork_task("src-1", "1", "fork-1").unwrap();
    let wt = task.worktree.path.clone();
    assert_ne!(wt, source.worktree.path);
    assert_eq!(read(&wt.join("a.txt")).as_deref(), Some("a"));
    assert!(!wt.join("b.txt").exists());
    assert!(
        recap.starts_with("This task is a fork of task src-1"),
        "{recap}"
    );
    assert!(recap.contains("Turn 1 request:\nÉcris a"), "{recap}");
    assert!(!recap.contains("Écris b"), "{recap}");
    assert_eq!(
        task.taint(),
        source.taint(),
        "what the recap carries taints the fork"
    );

    let created = &events(&harness, "fork-1", "task.created")[0];
    assert_eq!(
        events(&harness, "src-1", "task.created")[0]["branch"],
        "main"
    );
    assert!(created.get("branch").is_none());
    assert_eq!(created["forkedFrom"]["task"], "src-1");
    assert_eq!(created["forkedFrom"]["turn"], 1);
    assert_eq!(created["forkedFrom"]["recap"], recap.as_str());
    assert_eq!(created["account"], "travail-1");
    assert_eq!(created["instance"], "claude-travail-1");
    assert_eq!(
        created["base"],
        events(&harness, "src-1", "task.created")[0]["base"]
    );
    let forked = events(&harness, "src-1", "task.forked");
    assert_eq!(forked.len(), 1);
    assert_eq!(forked[0]["to"], "fork-1");
    assert_eq!(forked[0]["checkpoint"], created["forkedFrom"]["checkpoint"]);

    // The fork goes its own way; its changes count from the project.
    turn(
        &harness,
        &mut task,
        "Écris c",
        "open('c.txt', 'w').write('c')",
    );
    let checkpoint = events(&harness, "fork-1", "checkpoint.created");
    let paths: Vec<&str> = checkpoint[0]["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["a.txt", "c.txt"]);
    assert!(!source.worktree.path.join("c.txt").exists());
    assert_eq!(
        read(&source.worktree.path.join("b.txt")).as_deref(),
        Some("b")
    );
    harness.close_task(task).unwrap();
    harness.close_task(source).unwrap();

    // Reopened, the fork still knows where it comes from.
    let reopened = harness.reopen_task("fork-1").unwrap();
    assert!(
        reopened.recap.contains("Turn 1 request:\nÉcris a"),
        "{}",
        reopened.recap
    );
    assert!(
        reopened.recap.contains("Turn 1 request:\nÉcris c"),
        "{}",
        reopened.recap
    );
    assert!(!reopened.task.taint().is_empty());
    harness.close_task(reopened.task).unwrap();

    let again = harness.fork_task("src-1", "1", "fork-1").err();
    assert!(
        matches!(again, Some(HarnessError::TaskExists(_))),
        "{again:?}"
    );
    assert!(harness.fork_task("absent-1", "1", "fork-9").is_err());
    assert_checked(&harness, "src-1");
    assert_checked(&harness, "fork-1");
    assert_eq!(
        user_state(&repo),
        before,
        "the user's repository did not move"
    );
}

#[test]
fn a_session_without_a_project_forks_into_its_own_folder_and_a_user_folder_does_not() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = open(dir.path());
    let data = dir.path().join("data");

    let folder = session_folder(&data, "solo-1").unwrap();
    let mut solo = harness.create_task_in_folder(&folder, "solo-1").unwrap();
    turn(&harness, &mut solo, "Un", "open('a.txt', 'w').write('a')");
    turn(&harness, &mut solo, "Deux", "open('b.txt', 'w').write('b')");
    harness.close_task(solo).unwrap();
    let Forked { task, .. } = harness.fork_task("solo-1", "1", "solo-2").unwrap();
    let copy = task.worktree.path.clone();
    assert_eq!(copy, session_folder(&data, "solo-2").unwrap());
    assert_eq!(read(&copy.join("a.txt")).as_deref(), Some("a"));
    assert!(!copy.join("b.txt").exists());
    assert!(!copy.join(".git").exists());
    assert_eq!(read(&folder.join("b.txt")).as_deref(), Some("b"));
    harness.close_task(task).unwrap();

    // A folder of the user: worked in place, it is not copied away.
    let mine = dir.path().join("notes");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("n.txt"), "v0").unwrap();
    let mut task = harness.create_task_in_folder(&mine, "mine-1").unwrap();
    turn(&harness, &mut task, "Un", "open('n.txt', 'w').write('v1')");
    harness.close_task(task).unwrap();
    let refused = harness.fork_task("mine-1", "1", "mine-2").err();
    assert!(
        matches!(&refused, Some(HarnessError::Fork(why)) if why.contains("a folder of yours")),
        "{refused:?}"
    );
    assert!(harness.journal().task_events("mine-2").unwrap().is_empty());
    assert!(!data.join("sessions/mine-2").exists());

    // Going back is its contract: the folder takes the files of the checkpoint,
    // and the backup gives them back. The task is closed: reopened for it.
    std::fs::write(mine.join("n.txt"), "v2").unwrap();
    let restored = harness.restore_task("mine-1", "base").unwrap();
    assert_eq!(read(&mine.join("n.txt")).as_deref(), Some("v0"));
    harness.restore_task("mine-1", &restored.backup).unwrap();
    assert_eq!(read(&mine.join("n.txt")).as_deref(), Some("v2"));
    assert!(!mine.join(".git").exists());
    // The engine that reopens it reads both restores in its recap.
    let reopened = harness.reopen_task("mine-1").unwrap();
    assert_eq!(
        reopened.recap.matches("restored the task folder").count(),
        2
    );
    harness.close_task(reopened.task).unwrap();
}

/// A folder gone before its task opens: refused, and nothing of the task is left.
#[test]
fn a_task_in_a_folder_gone_leaves_nothing() {
    // `preflight` checks Python and the sandbox before the folder.
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let harness = open(dir.path());
    let gone = dir.path().join("gone");
    let error = harness
        .create_task_in_folder(&gone, "gone-1")
        .map(drop)
        .unwrap_err()
        .to_string();
    // Refused for its folder, not for anything checked before it.
    assert!(error.contains("folder not found"), "{error}");
    assert!(!dir.path().join("data/scratch/gone-1").exists());
}
