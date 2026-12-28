//! New tasks asked to work apart from a folder where sessions worked in place. No card is ever
//! answered yes here.
use super::NOTE;
use crate::engine::ScriptedEngine;
use crate::harness::checkpoints::copy::tests::{fingerprint, git, read, Bench};
use crate::harness::checkpoints::Copy;
use crate::harness::placement::{placement_and_reason, FolderReason, Placement};
use crate::harness::{
    CopyRelease, CopyState, HarnessError, Identity, Kept, NoCopy, Settled, Task, WorktreeCopy,
    WorktreeRelease,
};
use crate::permissions::PermissionMode;
use std::path::Path;

const HERE: &str = "in-place";
const APART: &str = "rule-1";

impl Bench {
    fn asked(&self, folder: &Path) -> Result<Result<(), NoCopy>, String> {
        let asked = self.harness.copy_on_request(folder);
        asked
            .map(|asked| asked.map_err(|(code, _)| code))
            .map_err(|error| error.to_string())
    }

    fn start(&self, folder: &Path, id: &str) -> Result<Task, HarnessError> {
        let identity = Identity::default();
        self.harness
            .create_task_in_copy(folder, id, PermissionMode::Auto, identity, None, vec![])
    }

    /// Starts `id` apart from the repository, runs `code` there, and closes it.
    fn ran(&self, id: &str, code: &str) {
        let mut task = self.start(&self.repo, id).unwrap();
        let code = format!("from pathlib import Path\n{code}");
        let mut engine = ScriptedEngine::from_cells(&[code]);
        self.harness.run_turn(&mut task, "GO", &mut engine).unwrap();
        self.harness.close_task(task).unwrap();
    }

    fn state(&self, id: &str) -> CopyState {
        match self.harness.worktree_copy(id).unwrap() {
            WorktreeCopy::Present(state) => *state,
            other => panic!("{other:?}"),
        }
    }

    fn release(&self, id: &str) -> CopyRelease {
        let seen = self.state(id);
        self.harness
            .release_copy(id, &seen, false, "token")
            .unwrap()
    }

    fn pinned(&self, id: &str) -> bool {
        let name = format!("refs/orcharness/checkpoints/{id}");
        !git(&self.repo, &["for-each-ref", &name]).is_empty()
    }
}

/// The folder stays the default place; asked for, a copy is made of its last commit. No session
/// in place loses anything, the right to commit there included.
#[test]
fn a_folder_already_worked_in_gives_a_copy_when_asked() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    let hook = bench.repo.join(".git/hooks/post-checkout");
    std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
    std::fs::write(&hook, "#!/bin/sh\ntouch hooked\n").unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o755);
    std::fs::set_permissions(&hook, mode).unwrap();
    bench.session(HERE, &bench.repo, &["Path('a.txt').write_text('mine\\n')"]);
    std::fs::write(bench.repo.join("untracked.txt"), "mine").unwrap();
    let before = fingerprint(&bench.repo);
    let head = git(&bench.repo, &["rev-parse", "HEAD"]);

    let data = bench.root.join("data");
    let folder = (Placement::Folder, Some(FolderReason::InPlace));
    assert_eq!(placement_and_reason(&data, &bench.repo).unwrap(), folder);
    assert_eq!(bench.asked(&bench.repo), Ok(Ok(())));
    let place = |expected| bench.harness.place_for(&bench.repo, expected, APART);
    let beside = bench.beside(APART);
    assert_eq!(
        place(Placement::Worktree).unwrap(),
        (Placement::Worktree, Some(beside.clone()))
    );
    assert_eq!(place(Placement::Folder).unwrap(), (Placement::Folder, None));
    assert!(!bench.root.join("repo.worktrees").exists(), "only asked");

    bench.ran(
        APART,
        "Path('work.txt').write_text(Path('a.txt').read_text())",
    );
    assert_eq!(read(&beside, "work.txt").unwrap(), "committed\n");
    assert_eq!(read(&beside, "untracked.txt"), None);
    assert_eq!(read(&beside, "hooked"), None);
    assert_eq!(git(&beside, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&beside, &["branch", "--show-current"]), "");
    assert_eq!(fingerprint(&bench.repo), before);
    assert!(!data.join("worktrees").join(APART).exists());
    assert!(!data.join("scratch").join(APART).join(NOTE).exists());

    // The next session in place writes the repository as before.
    let held = bench.harness.held_git_dirs(&bench.repo).unwrap();
    assert!(held.paths.is_empty(), "{:?}", held.paths);
    assert_eq!(placement_and_reason(&data, &bench.repo).unwrap(), folder);
    // Another start of the same task is refused, and touches nothing.
    assert!(matches!(
        bench.start(&bench.repo, APART),
        Err(HarnessError::TaskExists(_))
    ));
    assert!(beside.join("work.txt").exists());
}

/// What a session may have made is never used, whoever asks; nor is there anything to copy
/// without a repository or a commit.
#[test]
fn a_repository_a_session_made_gives_no_copy() {
    let refused = |bench: &Bench, code: NoCopy| {
        assert_eq!(bench.asked(&bench.repo), Ok(Err(code)));
        let place = bench
            .harness
            .place_for(&bench.repo, Placement::Worktree, APART);
        let said = place.unwrap_err();
        assert!(
            said.starts_with("no separate copy of this folder: "),
            "{said}"
        );
        let start = bench.start(&bench.repo, APART).err().unwrap();
        assert!(matches!(start, HarnessError::NoCopy(_)), "{start:?}");
        assert!(!bench.root.join("repo.worktrees").exists());
        let events = bench.harness.journal.task_events(APART).unwrap();
        assert!(events.is_empty());
    };

    let Some(bench) = Bench::new() else {
        return;
    };
    bench.session(HERE, &bench.repo, &[]);
    refused(&bench, NoCopy::NoRepository);
    // A confined kernel cannot make one; in full access, it does.
    let full = PermissionMode::Full;
    let mut maker = bench
        .harness
        .create_task_in_folder_with(&bench.repo, "maker", full, None)
        .unwrap();
    let init = "import subprocess\nsubprocess.run(['git', 'init', '-q'], check=True)";
    let mut engine = ScriptedEngine::from_cells(&[init]);
    bench
        .harness
        .run_turn(&mut maker, "GO", &mut engine)
        .unwrap();
    bench.harness.close_task(maker).unwrap();
    assert!(bench.repo.join(".git").is_dir(), "made by the session");
    git(&bench.repo, &["add", "."]);
    git(&bench.repo, &["commit", "-q", "-m", "init"]);
    refused(&bench, NoCopy::NoRepository);
    // Nor by a folder of it, or a linked worktree of it, where no session worked.
    let sub = bench.repo.join("sub");
    assert_eq!(bench.asked(&sub), Ok(Err(NoCopy::NoRepository)));
    let linked = bench.root.join("linked");
    let path = linked.to_str().unwrap();
    git(&bench.repo, &["worktree", "add", "-q", "--detach", path]);
    assert_eq!(bench.asked(&linked), Ok(Err(NoCopy::NoRepository)));

    let bench = Bench::new().unwrap();
    git(&bench.repo, &["init", "-q", "-b", "main"]);
    bench.session(HERE, &bench.repo, &[]);
    refused(&bench, NoCopy::NoCommit);

    // The folder of a session without a project is in nobody's repository.
    let own = bench.root.join("data/sessions/alone");
    std::fs::create_dir_all(&own).unwrap();
    assert_eq!(bench.asked(&own), Ok(Err(NoCopy::NoRepository)));
}

/// A folder inside the one worked in, or a linked worktree of its repository: the same rules,
/// with nothing written by asking.
#[test]
fn a_folder_around_which_sessions_worked_gives_a_copy_too() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(HERE, &bench.repo, &[]);
    let marks = || {
        let marks = std::fs::read_dir(bench.root.join("data/worked-folders"));
        marks.unwrap().count()
    };
    let known = marks();
    let sub = bench.repo.join("sub");
    assert_eq!(bench.asked(&sub), Ok(Ok(())));
    let linked = bench.root.join("linked");
    let path = linked.to_str().unwrap();
    git(&bench.repo, &["worktree", "add", "-q", "--detach", path]);
    // An ordinary worktree would run git where the session worked: refused once started.
    let data = bench.root.join("data");
    assert_eq!(
        placement_and_reason(&data, &linked).unwrap(),
        (Placement::Worktree, None)
    );
    assert!(bench.harness.create_task(&linked, "plain", "HEAD").is_err());
    let place = |folder: &Path| {
        let place = bench.harness.place_for(folder, Placement::Worktree, APART);
        place.unwrap().1
    };
    assert_eq!(place(&sub), Some(bench.beside(APART).join("sub")));
    assert_eq!(
        place(&linked),
        Some(bench.root.join("linked.worktrees/kernel-rule-1"))
    );
    assert_eq!(marks(), known);

    let task = bench.start(&sub, APART).unwrap();
    assert_eq!(task.worktree.path, bench.beside(APART).join("sub"));
    assert_eq!(task.copied_from.as_deref(), Some(sub.as_path()));
    bench.harness.close_task(task).unwrap();
}

/// What the user trusted in the folder is trusted in its copy, as it is there: nobody may be
/// there to answer the card of a scheduled task.
#[test]
fn a_copy_has_the_trust_of_the_folder_it_comes_from() {
    let Some(bench) = Bench::new() else {
        return;
    };
    let skill = bench.repo.join(".claude/skills/greet/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: greet\ndescription: Greets\n---\nHello\n",
    )
    .unwrap();
    bench.commit();
    bench.session(HERE, &bench.repo, &[]);
    let harness = &bench.harness;
    let declared = harness.project_trust(&bench.repo).unwrap().declarations;
    let digests: Vec<_> = declared.iter().map(|one| one.sha256.clone()).collect();
    assert!(!digests.is_empty());
    harness.trust_project(&bench.repo, &digests).unwrap();

    let mut task = bench.start(&bench.repo, APART).unwrap();
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Trusted);
    harness.close_task(task).unwrap();
    let mut task = harness.reopen_task(APART).unwrap().task;
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Trusted);
    // Not what the user never saw: the approver here refuses.
    std::fs::write(
        bench.beside(APART).join(".claude/skills/greet/SKILL.md"),
        "---\nname: greet\ndescription: Greets\n---\nOther\n",
    )
    .unwrap();
    assert_eq!(harness.settle_trust(&mut task).unwrap(), Settled::Declined);
    harness.close_task(task).unwrap();
}

/// Released, the room is given back; reopened, the copy is made again where it was. Work that
/// is only there keeps it, and a branch lets it go.
#[test]
fn a_released_copy_is_made_again_when_its_session_reopens() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(HERE, &bench.repo, &["Path('a.txt').write_text('mine')"]);
    // The lock of the project, which every release takes, stays there.
    let untouched = || {
        let found = fingerprint(&bench.repo).into_iter();
        // The branches deleted below rewrite the settings, as they were.
        let found = found.map(|(path, bytes, _)| (path, bytes));
        found
            .filter(|(path, _)| !path.ends_with("termorch-apply.lock"))
            .collect::<Vec<_>>()
    };
    let before = untouched();
    let root = bench.beside(APART);
    bench.ran(APART, "Path('work.txt').write_text('work')");

    // Nothing else has this file.
    let CopyRelease::Kept(reason, detail) = bench.release(APART) else {
        panic!("released");
    };
    assert_eq!(reason, Kept::Unrecoverable);
    assert!(detail.contains("work.txt"), "{detail}");
    let old = bench.harness.release_worktree(APART, false).unwrap();
    assert!(matches!(old, WorktreeRelease::Retained { .. }), "{old:?}");
    // Committed, on no branch.
    git(&root, &["add", "."]);
    git(&root, &["commit", "-q", "-m", "work"]);
    let work = git(&root, &["rev-parse", "HEAD"]);
    assert!(matches!(
        bench.release(APART),
        CopyRelease::Kept(Kept::Unrecoverable, _)
    ));
    assert_eq!(untouched(), before);

    git(&root, &["checkout", "-q", "-b", "feature"]);
    let seen = bench.state(APART);
    assert_eq!(seen.published.as_ref().unwrap().branch_name(), "feature");
    let ready = bench.harness.release_worktree(APART, true).unwrap();
    assert!(matches!(ready, WorktreeRelease::Ready { .. }), "{ready:?}");
    // Changed since it was seen: kept.
    std::fs::write(root.join("late.txt"), "late").unwrap();
    let late = bench.harness.release_copy(APART, &seen, false, "token");
    assert!(matches!(late.unwrap(), CopyRelease::Kept(Kept::Changed, _)));
    std::fs::remove_file(root.join("late.txt")).unwrap();
    let CopyRelease::Released(receipt) = bench.release(APART) else {
        panic!("kept");
    };
    assert_eq!((&receipt.path, &receipt.checkpoint), (&root, &work));
    assert!(!bench.root.join("repo.worktrees").exists());
    assert!(!git(&bench.repo, &["worktree", "list"]).contains(APART));
    let again = bench.harness.released_under(APART, "token").unwrap();
    assert_eq!(again, Some(receipt.clone()));
    assert_eq!(
        bench.harness.worktree_copy(APART).unwrap(),
        WorktreeCopy::Released(receipt)
    );

    // The branch may be gone meanwhile: the commit is pinned.
    git(&bench.repo, &["branch", "-q", "-D", "feature"]);
    let mut task = bench.harness.reopen_task(APART).unwrap().task;
    assert_eq!(read(&root, "work.txt").unwrap(), "work");
    assert_eq!(git(&root, &["rev-parse", "HEAD"]), work);
    let cell = "open('work.txt').read()";
    let ran = bench.harness.run_code(&mut task, "cell", cell, None, None);
    assert_eq!(ran.unwrap().0["value"], "'work'");
    bench.harness.close_task(task).unwrap();

    // A second time, from another commit, then deleted while it is released.
    git(&root, &["commit", "-q", "--allow-empty", "-m", "more"]);
    git(&root, &["branch", "feature"]);
    assert!(matches!(bench.release(APART), CopyRelease::Released(_)));
    assert!(bench.pinned(APART));
    assert_eq!(bench.harness.delete_task_and_copy(APART).unwrap(), None);
    assert!(!bench.pinned(APART));
    git(&bench.repo, &["branch", "-q", "-D", "feature"]);
    assert_eq!(untouched(), before);
}

/// The application stops in the middle of a release: moved aside, the copy goes back when
/// nothing said it was released, and goes for good otherwise.
#[test]
fn a_release_of_a_copy_cut_halfway_is_settled_at_the_next_opening() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(HERE, &bench.repo, &[]);
    bench.ran(APART, "pass");
    let root = bench.beside(APART);
    let aside = root.with_file_name(format!(".releasing-{APART}"));
    let record = |kind: &str| {
        let payload =
            serde_json::json!({ "checkpoint": bench.state(APART).checkpoint, "path": root });
        bench.harness.record(APART, None, kind, payload).unwrap();
    };
    record("task.worktree_release_started");
    std::fs::rename(&root, &aside).unwrap();
    bench.harness.settle_releases();
    assert!(root.join("a.txt").exists() && !aside.exists());

    record("task.worktree_release_started");
    record("task.worktree_released");
    std::fs::rename(&root, &aside).unwrap();
    bench.harness.settle_releases();
    assert!(!root.exists() && !aside.exists());
    assert!(!bench.root.join("repo.worktrees").exists());
    assert_eq!(bench.harness.delete_task_and_copy(APART).unwrap(), None);
}

/// The application stops while the copy is made: nothing of it stays, and nothing of the
/// user's goes. The task can then start.
#[test]
fn a_copy_cut_before_its_task_started_is_cleared() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(HERE, &bench.repo, &[]);
    let before = fingerprint(&bench.repo);
    let root = bench.beside(APART);
    let half_made = |id: &str| {
        let copy = bench.harness.copy_for(&bench.repo, id).unwrap().unwrap();
        bench.harness.note_copy(id, &copy).unwrap();
        let path = copy.root.to_str().unwrap();
        git(&bench.repo, &["worktree", "add", "-q", "--detach", path]);
        copy
    };
    half_made(APART);
    bench.harness.clear_cut_starts();
    assert!(!bench.root.join("repo.worktrees").exists());
    assert_eq!(fingerprint(&bench.repo), before);

    // Someone worked there since: theirs, left as it is.
    half_made(APART);
    std::fs::write(root.join("theirs.txt"), "theirs").unwrap();
    bench.harness.clear_cut_starts();
    assert_eq!(read(&root, "theirs.txt").unwrap(), "theirs");
    assert!(bench.start(&bench.repo, APART).is_err());
    std::fs::remove_file(root.join("theirs.txt")).unwrap();

    // By the same start, without waiting for an opening.
    bench.ran(APART, "Path('work.txt').write_text('work')");
    assert_eq!(read(&root, "work.txt").unwrap(), "work");
    // A note that came back says nothing against a task that started.
    let created = bench.harness.journal.task_events(APART).unwrap();
    let copy = Copy::of_task(&created[0].payload).unwrap();
    let note = bench.root.join("data/scratch").join(APART).join(NOTE);
    std::fs::write(&note, serde_json::to_vec(&copy).unwrap()).unwrap();
    bench.harness.clear_cut_starts();
    assert!(!note.exists());
    assert_eq!(read(&root, "work.txt").unwrap(), "work");

    // Deleted, it stays with what only it holds, named.
    let kept = bench.harness.delete_task_and_copy(APART).unwrap().unwrap();
    assert_eq!(kept.path, root);
    assert!(root.join("work.txt").exists());
}
