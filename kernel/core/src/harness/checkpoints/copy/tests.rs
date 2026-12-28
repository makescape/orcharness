//! Variants of a session in the user's own folder. No card is ever answered yes here: what
//! the kernel of a copy does, it does without one.
use crate::engine::ScriptedEngine;
use crate::harness::{
    CopyKept, Harness, HarnessConfig, NullSink, RequestKey, VariantFiles, VariantFork,
    VariantOutcome, VariantReceipt, VariantRefusal,
};
use crate::permissions::{Decision, PermissionMode, StaticApprover};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

const SOURCE: &str = "in-place";
const COPY: &str = "variant";

pub(in super::super) struct Bench {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub repo: PathBuf,
    pub harness: Harness,
}

fn open(root: &Path) -> Harness {
    let deny = Decision::Deny {
        reason: "no approval here".into(),
    };
    Harness::open(
        HarnessConfig::new(root.join("data")),
        Arc::new(StaticApprover(deny)),
        Arc::new(NullSink),
    )
    .unwrap()
}

pub(in super::super) fn git(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
    String::from_utf8(done.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

/// Files, index, refs and settings of the user, down to the file that holds them. What git
/// adds for a worktree is apart: its objects and its own directory.
pub(in super::super) fn fingerprint(repo: &Path) -> Vec<(PathBuf, Vec<u8>, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut found = Vec::new();
    let mut left = vec![repo.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.ends_with(".git/objects") || path.ends_with(".git/worktrees") {
                continue;
            }
            let meta = std::fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                left.push(path);
            } else {
                found.push((path.clone(), std::fs::read(&path).unwrap(), meta.ino()));
            }
        }
    }
    found.sort();
    found
}

impl Bench {
    /// `None` once skipped: turns run cells, which need the sandbox and Python.
    pub fn new() -> Option<Self> {
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        orcharness_kernel_python::find_python()?;
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        std::fs::write(repo.join("a.txt"), "committed\n").unwrap();
        std::fs::write(repo.join("sub/b.txt"), "committed\n").unwrap();
        Some(Self {
            _dir: dir,
            harness: open(&root),
            root,
            repo,
        })
    }

    pub fn commit(&self) {
        git(&self.repo, &["init", "-q", "-b", "main"]);
        git(&self.repo, &["add", "."]);
        git(&self.repo, &["commit", "-q", "-m", "init"]);
    }

    /// One turn for each of `codes`, in a session of `folder`.
    pub fn session(&self, id: &str, folder: &Path, codes: &[&str]) {
        let harness = &self.harness;
        let mut task = harness
            .create_task_in_folder_with(folder, id, PermissionMode::Auto, None)
            .unwrap();
        for code in codes {
            let code = format!("from pathlib import Path\n{code}");
            let mut engine = ScriptedEngine::from_cells(&[code]);
            harness.run_turn(&mut task, "GO", &mut engine).unwrap();
        }
        harness.close_task(task).unwrap();
    }

    fn ask(&self, id: &str, anchor_turn: u32, files: VariantFiles) -> VariantOutcome {
        let key = RequestKey {
            key_digest: format!("key of {id}"),
            request_digest: format!("{id} {anchor_turn} {files:?}"),
        };
        let asked = VariantFork {
            task_id: id.into(),
            anchor_turn,
            files,
            key,
        };
        self.harness.fork_variant(SOURCE, &asked).unwrap()
    }

    fn made(&self, id: &str, anchor_turn: u32, files: VariantFiles) -> VariantReceipt {
        match self.ask(id, anchor_turn, files) {
            VariantOutcome::Done(receipt) => *receipt,
            refused => panic!("{refused:?}"),
        }
    }

    fn refused(&self, files: VariantFiles) -> (VariantRefusal, String) {
        match self.ask(COPY, 0, files) {
            VariantOutcome::Refused(code, reason) => (code, reason),
            made => panic!("{made:?}"),
        }
    }

    pub fn beside(&self, id: &str) -> PathBuf {
        self.root
            .join("repo.worktrees")
            .join(format!("kernel-{id}"))
    }
}

fn keep(untracked: &[&str]) -> VariantFiles {
    VariantFiles::Keep {
        untracked: untracked.iter().map(|path| path.to_string()).collect(),
    }
}

pub(in super::super) fn read(folder: &Path, path: &str) -> Option<String> {
    std::fs::read_to_string(folder.join(path)).ok()
}

/// The files of now or those of the point, in a worktree beside the repository, whose kernel
/// reads Git without a card and writes nothing of the repository. The source keeps its files,
/// its index and its branches.
#[test]
fn a_variant_works_in_a_worktree_beside_the_repository_and_reads_git() {
    for inside in ["", "sub"] {
        let Some(bench) = Bench::new() else {
            return;
        };
        bench.commit();
        let folder = bench.repo.join(inside);
        let file = if inside.is_empty() { "a.txt" } else { "b.txt" };
        std::fs::write(folder.join("mine.txt"), "untracked").unwrap();
        std::fs::write(folder.join(".env"), "KEY=x").unwrap();
        let turn = |n: u32| {
            format!("Path('{file}').write_text('turn {n}\\n'); Path('{n}.txt').write_text('{n}')")
        };
        bench.session(SOURCE, &folder, &[&turn(1), &turn(2)]);
        std::fs::write(bench.repo.join("staged.txt"), "staged").unwrap();
        git(&bench.repo, &["add", "staged.txt"]);
        let before = fingerprint(&bench.repo);
        let head = git(&bench.repo, &["rev-parse", "HEAD"]);

        let now = bench.made(COPY, 1, keep(&["mine.txt"]));
        let then = bench.made("then", 1, VariantFiles::FromPoint);
        assert_eq!(fingerprint(&bench.repo), before);
        assert_eq!(now.copied, ["mine.txt"]);
        assert_eq!(now.left_out, [".env", "1.txt", "2.txt"]);
        assert_eq!(
            (&then.copied, &then.left_out),
            (&vec![], &vec![".env".to_owned()])
        );
        for (receipt, id) in [(&now, COPY), (&then, "then")] {
            assert!(receipt.worktree);
            assert_eq!(receipt.repo, bench.repo);
            let root = bench.beside(id);
            let at = if inside.is_empty() {
                root.clone()
            } else {
                root.join(inside)
            };
            assert_eq!(receipt.folder.as_deref(), Some(at.as_path()));
            assert_eq!(git(&root, &["rev-parse", "HEAD"]), receipt.checkpoint);
            assert_eq!(git(&root, &["rev-parse", "HEAD^"]), head);
            // Made after the point, in the session's folder or outside it.
            let staged = id == COPY || !inside.is_empty();
            assert_eq!(read(&root, "staged.txt").is_some(), staged);
            assert_eq!(read(&at, "mine.txt").unwrap(), "untracked");
            assert!(read(&at, ".env").is_none());
        }
        let (now, then) = (now.folder.unwrap(), then.folder.unwrap());
        assert_eq!(read(&now, file).unwrap(), "turn 2\n");
        assert_eq!(read(&then, file).unwrap(), "turn 1\n");
        assert_eq!(
            (read(&then, "1.txt"), read(&then, "2.txt")),
            (Some("1".into()), None)
        );

        if !inside.is_empty() {
            // Its `.git` is above the folder of the session, as for the source: closed.
            continue;
        }
        let mut task = bench.harness.reopen_task(COPY).unwrap().task;
        assert_eq!(task.mode(), PermissionMode::Auto);
        let code = "import subprocess\n\
             def run(*args):\n    \
                 r = subprocess.run(('git',) + args, capture_output=True, text=True)\n    \
                 return r.returncode, r.stdout.strip()\n\
             Path = __import__('pathlib').Path\n\
             Path('work.txt').write_text('work')\n\
             [run('rev-parse', 'HEAD'), run('status', '--short'), run('log', '-1', '--format=%P'),\n \
              run('update-ref', 'refs/heads/new', 'HEAD')[0] != 0]";
        let (result, _) = bench
            .harness
            .run_code(&mut task, "cell", code, None, None)
            .unwrap();
        let expected = format!(
            "[(0, '{}'), (0, '?? work.txt'), (0, '{head}'), True]",
            git(&now, &["rev-parse", "HEAD"])
        );
        assert_eq!(result["value"], expected, "{result}");
        bench.harness.close_task(task).unwrap();
        assert_eq!(fingerprint(&bench.repo), before);
        assert!(!bench.root.join("data/worktrees").join(COPY).exists());
    }
}

/// A session opened in a linked worktree, as the app's `/wt` does: its copies go beside it.
#[test]
fn a_session_in_a_linked_worktree_has_its_variants_beside_it() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    let work = bench.root.join("repo.worktrees/work");
    git(
        &bench.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "work",
            work.to_str().unwrap(),
        ],
    );
    bench.session(SOURCE, &work, &["Path('a.txt').write_text('turn 1\\n')"]);
    let made = bench.made(COPY, 1, keep(&[]));
    assert_eq!(made.folder.as_deref(), Some(bench.beside(COPY).as_path()));
    assert_eq!(made.repo, work);
    assert_eq!(read(&bench.beside(COPY), "a.txt").unwrap(), "turn 1\n");
    // The worktree it was made from is gone: its own still goes, and the other one stays.
    git(
        &bench.repo,
        &["worktree", "remove", "--force", work.to_str().unwrap()],
    );
    assert_eq!(bench.harness.delete_task_and_copy(COPY).unwrap(), None);
    assert!(!bench.beside(COPY).exists());
    assert_eq!(git(&bench.repo, &["worktree", "list"]).lines().count(), 1);
}

#[test]
fn a_folder_without_git_or_without_a_commit_has_no_variant() {
    let Some(bench) = Bench::new() else {
        return;
    };
    let write = "Path('a.txt').write_text('turn')";
    bench.session(SOURCE, &bench.repo, &[write]);
    let events = bench.harness.journal.task_events(SOURCE).unwrap().len();
    for files in [keep(&[]), VariantFiles::FromPoint] {
        let (code, reason) = bench.refused(files);
        assert_eq!(code, VariantRefusal::NoRepository);
        assert!(reason.contains("in no Git repository"), "{reason}");
    }
    // Made since the session began: by it or by the user, nothing tells.
    bench.commit();
    let (code, reason) = bench.refused(keep(&[]));
    assert_eq!(code, VariantRefusal::NoRepository);
    assert!(reason.contains("may be of its making"), "{reason}");
    assert_eq!(
        bench.harness.journal.task_events(SOURCE).unwrap().len(),
        events
    );
    assert!(!bench.root.join("repo.worktrees").exists());

    let Some(bench) = Bench::new() else {
        return;
    };
    git(&bench.repo, &["init", "-q"]);
    bench.session(SOURCE, &bench.repo, &[write]);
    let (code, reason) = bench.refused(keep(&[]));
    assert_eq!(code, VariantRefusal::NoCommit);
    assert!(reason.contains("no commit yet"), "{reason}");
    assert!(!bench.root.join("repo.worktrees").exists());
}

/// Sessions of an earlier version left no note of the repository: it is older than they are.
#[test]
fn a_session_of_an_earlier_version_has_variants_too() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(SOURCE, &bench.repo, &["Path('a.txt').write_text('turn')"]);
    for mark in std::fs::read_dir(bench.root.join("data/worked-folders")).unwrap() {
        let mark = mark.unwrap().path();
        if mark.extension().is_some_and(|kind| kind == "git") {
            std::fs::remove_file(mark).unwrap();
        }
    }
    bench.made(COPY, 1, keep(&[]));
}

/// With its session, the copy goes when it holds nothing more; it stays, and is named, when
/// it does or when another session works there.
#[test]
fn a_deleted_variant_leaves_its_copy_only_when_it_holds_more() {
    let Some(bench) = Bench::new() else {
        return;
    };
    bench.commit();
    bench.session(SOURCE, &bench.repo, &["Path('a.txt').write_text('turn')"]);
    let before = fingerprint(&bench.repo);
    let marks = || {
        std::fs::read_dir(bench.root.join("data/worked-folders"))
            .unwrap()
            .count()
    };
    let known = marks();

    bench.made("untouched", 1, keep(&[]));
    assert_eq!(
        bench.harness.delete_task_and_copy("untouched").unwrap(),
        None
    );
    assert!(!bench.root.join("repo.worktrees").exists());
    assert_eq!(marks(), known);

    bench.made("worked", 1, keep(&[]));
    let root = bench.beside("worked");
    std::fs::write(root.join("work.txt"), "work").unwrap();
    let kept = bench
        .harness
        .delete_task_and_copy("worked")
        .unwrap()
        .unwrap();
    assert_eq!(kept.path, root);
    assert!(kept.why.to_string().contains("work.txt"), "{}", kept.why);
    assert_eq!(read(&root, "work.txt").unwrap(), "work");
    assert!(bench
        .harness
        .journal
        .task_events("worked")
        .unwrap()
        .is_empty());

    bench.made("shared", 1, keep(&[]));
    let root = bench.beside("shared");
    bench.session("guest", &root, &[]);
    let kept = bench
        .harness
        .delete_task_and_copy("shared")
        .unwrap()
        .unwrap();
    assert_eq!(kept.why, CopyKept::Shared);
    assert!(root.join("a.txt").exists());
    // The guest never owned the folder: it stays with the last of them too.
    assert_eq!(bench.harness.delete_task_and_copy("guest").unwrap(), None);
    assert!(root.join("a.txt").exists());
    // Nor does the source take anything with it.
    assert_eq!(bench.harness.delete_task_and_copy(SOURCE).unwrap(), None);
    assert_eq!(fingerprint(&bench.repo), before);
}

/// The application stops while the copy is made: the same request makes it whole, once.
#[test]
fn a_copy_cut_while_it_was_made_is_made_again_by_the_same_request() {
    for cut in ["task.created", "task.forked"] {
        let Some(bench) = Bench::new() else {
            return;
        };
        bench.commit();
        bench.session(SOURCE, &bench.repo, &["Path('a.txt').write_text('turn')"]);
        let journal = bench.root.join("data/journal.sqlite3");
        let database = rusqlite::Connection::open(journal).unwrap();
        database
            .execute_batch(&format!(
                "CREATE TRIGGER stop BEFORE INSERT ON events WHEN NEW.kind = '{cut}'
                 BEGIN SELECT RAISE(FAIL, 'injected stop'); END;"
            ))
            .unwrap();
        let asked = VariantFork {
            task_id: COPY.into(),
            anchor_turn: 1,
            files: keep(&[]),
            key: RequestKey {
                key_digest: format!("key of {COPY}"),
                request_digest: format!("{COPY} 1 {:?}", keep(&[])),
            },
        };
        assert!(bench.harness.fork_variant(SOURCE, &asked).is_err());
        database.execute_batch("DROP TRIGGER stop").unwrap();
        let root = bench.beside(COPY);
        if cut == "task.created" {
            assert!(
                !root.exists(),
                "an error leaves nothing beside the repository"
            );
            // A process killed there does: as git left it, half made.
            let begun = bench.harness.journal.task_events(SOURCE).unwrap();
            let begun = begun
                .iter()
                .find(|e| e.kind == "task.fork_started")
                .unwrap();
            let commit = begun.payload["checkpoint"].as_str().unwrap();
            let path = root.to_str().unwrap();
            git(
                &bench.repo,
                &["worktree", "add", "-q", "--detach", path, commit],
            );
            let admin = bench.repo.join(".git/worktrees/kernel-variant/locked");
            std::fs::write(admin, "initializing").unwrap();
            std::fs::remove_file(root.join("a.txt")).unwrap();
        }
        let bench = Bench {
            harness: open(&bench.root),
            ..bench
        };
        let made = bench.made(COPY, 1, keep(&[]));
        assert_eq!(made.folder.as_deref(), Some(root.as_path()), "{cut}");
        assert_eq!(read(&root, "a.txt").unwrap(), "turn", "{cut}");
        assert_eq!(git(&bench.repo, &["worktree", "list"]).lines().count(), 2);
        assert_eq!(bench.made(COPY, 1, keep(&[])), made);
        // Whole again: its own variants, and its deletion, work.
        assert_eq!(bench.harness.delete_task_and_copy(COPY).unwrap(), None);
        assert!(!root.exists());
    }
}
