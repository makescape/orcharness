//! Publish (`changes.publish`) and rebase (`changes.rebase`) of a real task: a
//! real kernel writes the change in a turn, real git moves the project, and a
//! local bare repository plays `origin`. No account, no network, no `gh`.
use crate::support::{git, python, repo, tempdir, Collect};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use termorcharness::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use termorcharness::flags::Flags;
use termorcharness::harness::{GhProgram, PublishRequest, PublishTools, Published};
use termorcharness::permissions::{Decision, StaticApprover};
use termorcharness::{Harness, HarnessConfig, HarnessError, Task};

fn open(dir: &Path, flags: &[&str]) -> Harness {
    let data = dir.join("data");
    let mut config = HarnessConfig::new(&data);
    let flags: Vec<String> = flags.iter().map(|f| f.to_string()).collect();
    config.flags = Flags::load(&data, None, &flags).unwrap();
    Harness::open(
        config,
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(Collect::default()),
    )
    .unwrap()
}

/// The project, its own identity (publish commits with the user's git
/// configuration: nothing of the developer's may sign here), and `origin` a
/// local bare repository holding `main`.
fn project(dir: &Path) -> (PathBuf, PathBuf) {
    let repo = repo(dir);
    for (key, value) in [
        ("user.name", "Kevin Test"),
        ("user.email", "kevin@example.com"),
        ("commit.gpgsign", "false"),
        ("push.gpgsign", "false"),
    ] {
        git(&repo, &["config", key, value]);
    }
    let bare = dir.join("origin.git");
    git(dir, &["init", "-q", "--bare", bare.to_str().unwrap()]);
    git(&repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
    git(&repo, &["push", "-q", "origin", "main"]);
    (repo, bare)
}

fn turn(harness: &Harness, task: &mut Task, cell: &str) {
    let mut engine = ScriptedEngine::from_cells(&[cell]);
    harness.run_turn(task, "Change", &mut engine).unwrap();
}

/// The project moves on: a commit of its own on `main`.
fn project_moves(repo: &Path, data: &str) -> String {
    std::fs::write(repo.join("data.csv"), data).unwrap();
    git(repo, &["commit", "-q", "-am", "the project moves"]);
    git(repo, &["rev-parse", "HEAD"])
}

fn tools() -> PublishTools {
    PublishTools {
        gh: GhProgram::Absent,
        timeout: Duration::from_secs(60),
    }
}

fn publish(harness: &Harness, task: &str, branch: &str) -> Result<Published, HarnessError> {
    let request = PublishRequest {
        branch: Some(branch.into()),
        ..Default::default()
    };
    harness.publish_changes_with(task, &request, &tools())
}

#[test]
fn a_moved_project_refuses_apply_until_the_task_is_rebased() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, _) = project(dir.path());
    let harness = open(dir.path(), &["changes.rebase"]);
    // Two changes one line apart: git merges them, but the task's patch no
    // longer finds its context, so apply refuses.
    let lines = |lyon: u32, paris: u32| {
        format!("ville,ventes\nLyon,{lyon}\nNantes,5\nParis,{paris}\nLille,1\nNice,2\n")
    };
    project_moves(&repo, &lines(3, 7));
    let mut task = harness.create_task(&repo, "e2e-rebase", "HEAD").unwrap();
    let old_base = task.worktree.base.clone();
    let cell = format!(
        "open('data.csv', 'w', newline='').write({:?})\nopen('notes.txt', 'w', newline='').write('vu\\n')",
        lines(30, 7)
    );
    turn(&harness, &mut task, &cell);
    let head = project_moves(&repo, &lines(3, 70));
    let refused = harness.apply_changes("e2e-rebase");
    assert!(
        matches!(refused, Err(HarnessError::Apply(_))),
        "{refused:?}"
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("data.csv")).unwrap(),
        lines(3, 70),
        "a refused apply writes nothing"
    );

    let rebased = harness.rebase_checkpoint(&mut task, false).unwrap();
    assert_eq!(
        (rebased.old_base.as_str(), rebased.new_base.as_str()),
        (old_base.as_str(), head.as_str())
    );
    assert!(rebased.conflicts.is_empty());
    let wt = task.worktree.path.clone();
    assert_eq!(
        std::fs::read_to_string(wt.join("data.csv")).unwrap(),
        lines(30, 70),
        "both changes in the task's folder"
    );
    // The next turn runs on the rebased folder, in a new kernel.
    turn(
        &harness,
        &mut task,
        "open('more.txt', 'w', newline='').write(open('data.csv').read())",
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("more.txt")).unwrap(),
        lines(30, 70)
    );
    harness.close_task(task).unwrap();

    harness.apply_changes("e2e-rebase").unwrap();
    assert_eq!(
        std::fs::read_to_string(repo.join("data.csv")).unwrap(),
        lines(30, 70)
    );
    assert_eq!(
        std::fs::read_to_string(repo.join("notes.txt")).unwrap(),
        "vu\n"
    );
    // Apply writes the working copy only: HEAD is the project's own commit.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head);
}

#[test]
fn publish_pushes_one_commit_whose_parent_is_the_base() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, bare) = project(dir.path());
    let harness = open(dir.path(), &["changes.publish"]);
    let mut task = harness.create_task(&repo, "e2e-pub", "HEAD").unwrap();
    let base = task.worktree.base.clone();
    turn(
        &harness,
        &mut task,
        "open('a.txt', 'w', newline='').write('a\\n')",
    );
    turn(
        &harness,
        &mut task,
        "open('b.txt', 'w', newline='').write('b\\n')",
    );
    harness.close_task(task).unwrap();
    let head_before = git(&repo, &["rev-parse", "HEAD"]);
    let status_before = git(&repo, &["status", "--porcelain", "--untracked-files=all"]);

    let published = publish(&harness, "e2e-pub", "e2e").unwrap();
    assert_eq!(published.branch, "termorcharness/e2e");
    assert_eq!(
        published.pull_request, None,
        "a local origin is no platform"
    );
    let pushed = git(&bare, &["rev-parse", "refs/heads/termorcharness/e2e"]);
    assert_eq!(pushed, published.commit);
    // One commit, its only parent the base, holding both turns' files.
    assert_eq!(
        git(&bare, &["rev-list", "--parents", "-n", "1", &pushed]),
        format!("{pushed} {base}")
    );
    assert_eq!(
        git(&bare, &["ls-tree", "--name-only", &pushed]),
        "a.txt\nb.txt\ndata.csv"
    );
    // The checkpoint commits stayed on this machine.
    assert!(git(&bare, &["for-each-ref", "refs/termorcharness"]).is_empty());
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(
        git(&repo, &["status", "--porcelain", "--untracked-files=all"]),
        status_before
    );
}

#[test]
fn publish_after_a_rebase_counts_from_the_new_base() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, bare) = project(dir.path());
    let harness = open(dir.path(), &["changes.publish", "changes.rebase"]);
    let mut task = harness.create_task(&repo, "e2e-both", "HEAD").unwrap();
    turn(
        &harness,
        &mut task,
        "open('a.txt', 'w', newline='').write('a\\n')",
    );
    harness.close_task(task).unwrap();
    let head = project_moves(&repo, "ville,ventes\nLyon,4\n");

    // A closed task: reopened, rebased, closed.
    let rebased = harness.rebase_task("e2e-both", false).unwrap();
    assert_eq!(rebased.new_base, head);
    let published = publish(&harness, "e2e-both", "both").unwrap();
    assert_eq!(published.base, head);
    assert_eq!(published.files, ["a.txt"]);
    let pushed = git(&bare, &["rev-parse", "refs/heads/termorcharness/both"]);
    assert_eq!(
        git(&bare, &["rev-list", "--parents", "-n", "1", &pushed]),
        format!("{pushed} {head}")
    );
    assert_eq!(
        git(&bare, &["show", &format!("{pushed}:data.csv")]),
        "ville,ventes\nLyon,4",
        "the project's change is in the base, not in the published commit"
    );
}

/// Asks to publish from inside its own turn, after its first cell.
struct PublishingMidTurn<'a> {
    harness: &'a Harness,
    cells: ScriptedEngine,
    asked: Option<Result<Published, HarnessError>>,
}

impl Engine for PublishingMidTurn<'_> {
    fn name(&self) -> &str {
        "publishing-mid-turn"
    }

    fn start_turn(&mut self, consigne: &str) -> Result<(), EngineError> {
        self.cells.start_turn(consigne)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if last.is_some() && self.asked.is_none() {
            self.asked = Some(publish(self.harness, "e2e-turn", "turn"));
        }
        self.cells.next(last)
    }
}

#[test]
fn publish_is_refused_during_a_turn() {
    if python().is_none() {
        return;
    }
    let dir = tempdir();
    let (repo, bare) = project(dir.path());
    let harness = open(dir.path(), &["changes.publish"]);
    let mut task = harness.create_task(&repo, "e2e-turn", "HEAD").unwrap();
    // A first turn leaves a checkpoint: only the running turn stands in the way.
    turn(
        &harness,
        &mut task,
        "open('a.txt', 'w', newline='').write('a\\n')",
    );
    let mut engine = PublishingMidTurn {
        harness: &harness,
        cells: ScriptedEngine::from_cells(&["open('b.txt', 'w', newline='').write('b\\n')"]),
        asked: None,
    };
    harness.run_turn(&mut task, "Encore", &mut engine).unwrap();
    match engine.asked {
        Some(Err(HarnessError::TurnRunning(2))) => {}
        other => panic!("{other:?}"),
    }
    let events = harness.journal().task_events("e2e-turn").unwrap();
    assert!(
        !events.iter().any(|e| e.kind.starts_with("task.publish")),
        "nothing journaled into the running turn"
    );
    assert!(git(&repo, &["branch", "--list", "termorcharness/*"]).is_empty());
    assert!(git(&bare, &["for-each-ref", "refs/heads/termorcharness"]).is_empty());
    // Once the turn is over, the same request publishes both turns.
    harness.close_task(task).unwrap();
    let published = publish(&harness, "e2e-turn", "turn").unwrap();
    let mut files = published.files;
    files.sort();
    assert_eq!(files, ["a.txt", "b.txt"]);
}
