//! Turns taken back and put back with their files in a folder of the user, on closed tasks,
//! as the client asks for it. A stop of the application is a panic between two files: what the
//! journal and the folder then hold is what a killed process leaves.
use super::*;
use crate::engine::{Engine, EngineError, EngineStep, ScriptedEngine, ToolResult};
use crate::harness::checkpoints::history::{RequestKey, TurnFiles, TurnHistoryLookup};
use crate::harness::{HarnessConfig, NullSink, TurnHistoryOutcome, TurnHistoryReceipt};
use crate::permissions::{Decision, PermissionMode, StaticApprover};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

const TASK: &str = "in-place";

type Meanwhile = Box<dyn FnOnce()>;

thread_local! {
    /// Files still written before something happens.
    static BEFORE: RefCell<Option<(usize, Meanwhile)>> = const { RefCell::new(None) };
}

pub(super) fn before_a_file() {
    let now = BEFORE.with_borrow_mut(|before| match before.take() {
        Some((0, event)) => Some(event),
        later => {
            *before = later.map(|(files, event)| (files - 1, event));
            None
        }
    });
    if let Some(event) = now {
        event();
    }
}

fn after_files(files: usize, event: impl FnOnce() + 'static) {
    BEFORE.set(Some((files, Box::new(event))));
}

struct Bench {
    dir: tempfile::TempDir,
    harness: Harness,
}

fn open(dir: &Path) -> Harness {
    Harness::open(
        HarnessConfig::new(dir.join("data")),
        Arc::new(StaticApprover(Decision::Allow)),
        Arc::new(NullSink),
    )
    .unwrap()
}

/// `None` once skipped: turns run cells, which need the sandbox and Python.
fn bench() -> Option<Bench> {
    orcharness_kernel_sandbox::testing::backend_or_skip()?;
    orcharness_kernel_python::find_python()?;
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("folder")).unwrap();
    let harness = open(dir.path());
    Some(Bench { dir, harness })
}

fn git(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {done:?}");
    String::from_utf8_lossy(&done.stdout).into_owned()
}

/// Another engine turn while this one runs.
struct During<'a> {
    inner: ScriptedEngine,
    then: Option<Box<dyn FnOnce() + Send + 'a>>,
}

impl Engine for During<'_> {
    fn name(&self) -> &str {
        "scripted"
    }

    fn start_turn(&mut self, prompt: &str) -> Result<(), EngineError> {
        self.inner.start_turn(prompt)
    }

    fn next(&mut self, last: Option<ToolResult>) -> Result<EngineStep, EngineError> {
        if last.is_some() {
            if let Some(then) = self.then.take() {
                then();
            }
        }
        self.inner.next(last)
    }
}

impl Bench {
    fn folder(&self) -> PathBuf {
        self.dir.path().join("folder")
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.folder().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    /// The folder becomes a repository with everything committed, and changes nobody committed.
    fn repository(&self) {
        let folder = self.folder();
        git(&folder, &["init", "-q", "-b", "main"]);
        git(&folder, &["add", "."]);
        git(&folder, &["commit", "-q", "-m", "init"]);
        self.write("staged.txt", "staged");
        git(&folder, &["add", "staged.txt"]);
        self.write("staged.txt", "staged, then edited");
    }

    /// One turn whose only cell is `code`, in the folder.
    fn turn(&self, code: &str) {
        self.turn_of(TASK, code, None);
    }

    fn turn_of(&self, id: &str, code: &str, then: Option<Box<dyn FnOnce() + Send + '_>>) {
        let known = self.harness.journal.task_events(id).unwrap();
        let mut task = if known.is_empty() {
            let mut task = self
                .harness
                .create_task_in_folder(&self.folder(), id)
                .unwrap();
            self.harness
                .set_mode(&mut task, PermissionMode::Full)
                .unwrap();
            task
        } else {
            self.harness.reopen_task(id).unwrap().task
        };
        let code = format!("from pathlib import Path\nimport os, shutil\n{code}");
        let mut engine = During {
            inner: ScriptedEngine::from_cells(&[code]),
            then,
        };
        self.harness.run_turn(&mut task, "GO", &mut engine).unwrap();
        self.harness.close_task(task).unwrap();
    }

    fn ask(
        &self,
        redo: bool,
        turn: u32,
        files: Option<TurnFiles>,
        key: &str,
    ) -> Result<TurnHistoryOutcome, HarnessError> {
        self.harness.change_closed_turn(
            TASK,
            &TurnChange {
                redo,
                expected_turn: turn,
                files,
                key: Some(RequestKey {
                    key_digest: key.into(),
                    request_digest: format!("{redo} {turn} {files:?}"),
                }),
            },
        )
    }

    fn done(&self, redo: bool, turn: u32, key: &str) -> TurnHistoryReceipt {
        match self.ask(redo, turn, Some(TurnFiles::Restore), key).unwrap() {
            TurnHistoryOutcome::Done(receipt) => receipt,
            other => panic!("{other:?}"),
        }
    }

    fn refused(&self, redo: bool, turn: u32) -> (TurnHistoryRefusal, Vec<String>) {
        let seen = seen(&self.folder());
        let events = self.harness.journal.task_events(TASK).unwrap().len();
        let refused = match self
            .ask(redo, turn, Some(TurnFiles::Restore), "no")
            .unwrap()
        {
            TurnHistoryOutcome::Refused(refused) => refused,
            other => panic!("{other:?}"),
        };
        assert_eq!(seen, self::seen(&self.folder()), "nothing is written");
        let since = self
            .harness
            .journal
            .task_events(TASK)
            .unwrap()
            .split_off(events);
        assert!(since.iter().all(|e| !e.kind.starts_with("checkpoint.")));
        (refused.code, refused.paths)
    }

    /// The application stops after `files` files of the change, then starts again.
    fn cut(self, redo: bool, turn: u32, files: usize, key: &str) -> Self {
        after_files(files, || panic!("the application stops here"));
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _ = self.ask(redo, turn, Some(TurnFiles::Restore), key);
        }));
        assert!(stopped.is_err(), "it did not stop");
        let Self { dir, harness } = self;
        drop(harness);
        let harness = open(dir.path());
        Self { dir, harness }
    }
}

/// Everything beneath the folder, `.git` included: what each path holds, its permission bits,
/// and the file itself, which a rewrite replaces.
type Seen = BTreeMap<String, (Vec<u8>, u32, u64, i64)>;

fn seen(folder: &Path) -> Seen {
    let mut found = BTreeMap::new();
    let mut left = vec![folder.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let meta = std::fs::symlink_metadata(&path).unwrap();
            let name = path.strip_prefix(folder).unwrap().display().to_string();
            let bytes = if meta.is_dir() {
                left.push(path);
                Vec::new()
            } else if meta.is_symlink() {
                let to = std::fs::read_link(&path).unwrap();
                to.display().to_string().into_bytes()
            } else {
                std::fs::read(&path).unwrap()
            };
            let modified = if meta.is_dir() { 0 } else { meta.mtime_nsec() };
            found.insert(name, (bytes, meta.mode(), meta.ino(), modified));
        }
    }
    found
}

/// What the files hold, and their permission bits.
fn held(seen: &Seen) -> BTreeMap<String, (Vec<u8>, u32)> {
    seen.iter()
        .map(|(path, (bytes, mode, ..))| (path.clone(), (bytes.clone(), *mode)))
        .collect()
}

/// Everything a turn can do to files, in a repository and in a plain folder: undone, each is
/// back byte for byte; redone, as the turn left it. The rest is not even rewritten.
#[test]
fn only_the_files_of_the_turn_go_back_and_come_back_byte_for_byte() {
    for repository in [true, false] {
        let Some(bench) = bench() else {
            return;
        };
        let folder = bench.folder();
        bench.write(".gitattributes", "* text=auto\n");
        bench.write(".gitignore", "*.log\nnode_modules/\n");
        bench.write("crlf.txt", "one\r\ntwo\r\n");
        bench.write("deleted/only.txt", "deleted by the turn");
        bench.write(
            "old name.txt",
            "the same content under two names, one after the other",
        );
        // A checkpoint tracks executability. Start with explicit read permissions so
        // making the file executable does not also grant reads under a private umask.
        for (name, mode) in [("tool.sh", 0o644), ("private.sh", 0o600)] {
            bench.write(name, "#!/bin/sh\n");
            std::fs::set_permissions(folder.join(name), std::fs::Permissions::from_mode(mode))
                .unwrap();
        }
        bench.write("becomes a folder", "a file");
        bench.write("becomes a file/in.txt", "in a folder");
        bench.write("secret.txt", "mode 600");
        bench.write("mine.sh", "mode 744");
        bench.write("untouched.txt", "untouched");
        bench.write("kept.log", "ignored");
        std::fs::set_permissions(
            folder.join("secret.txt"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        std::fs::set_permissions(
            folder.join("mine.sh"),
            std::fs::Permissions::from_mode(0o744),
        )
        .unwrap();
        if repository {
            bench.repository();
        }
        let before = seen(&folder);
        bench.turn(
            "Path('crlf.txt').write_bytes(b'one\\ntwo\\r\\nthree \\xff')\n\
             shutil.rmtree('deleted')\n\
             os.rename('old name.txt', 'new name é.txt')\n\
             os.chmod('tool.sh', 0o755)\n\
             os.chmod('private.sh', 0o700)\n\
             os.remove('becomes a folder'); os.mkdir('becomes a folder')\n\
             Path('becomes a folder/in.txt').write_text('now in it')\n\
             shutil.rmtree('becomes a file'); Path('becomes a file').write_text('a file')\n\
             Path('secret.txt').write_text('still 600')\n\
             Path('mine.sh').write_text('still 744')\n\
             os.makedirs('new/deep'); Path('new/deep/file.txt').write_text('new')\n\
             Path('kept.log').write_text('ignored, changed by the turn')\n\
             os.mkdir('node_modules'); Path('node_modules/x.js').write_text('x')",
        );
        // By hand since: files the turn did not touch, one of them new.
        bench.write("untouched.txt", "by hand");
        bench.write("by hand.txt", "by hand");
        let after = seen(&folder);

        let undone = bench.done(false, 1, "undo");
        assert_eq!(undone.files, TurnFilesEffect::Restored);
        assert!(undone.left.is_empty());
        let mut paths = undone.changed_files.clone();
        paths.sort();
        assert_eq!(
            paths,
            [
                "becomes a file",
                "becomes a file/in.txt",
                "becomes a folder",
                "becomes a folder/in.txt",
                "crlf.txt",
                "deleted/only.txt",
                "mine.sh",
                "new name é.txt",
                "new/deep/file.txt",
                "old name.txt",
                "private.sh",
                "secret.txt",
                "tool.sh",
            ]
        );
        let now = seen(&folder);
        let mut expected = held(&before);
        let by_hand = held(&after);
        for path in ["untouched.txt", "by hand.txt", "kept.log", "node_modules"] {
            expected.insert(path.into(), by_hand[path].clone());
        }
        expected.insert(
            "node_modules/x.js".into(),
            by_hand["node_modules/x.js"].clone(),
        );
        assert_eq!(held(&now), expected, "repository: {repository}");
        // The same files, not copies of them: the user's repository and what was not the turn's.
        for (path, was) in &after {
            if path.starts_with(".git") || path == "untouched.txt" || path == "kept.log" {
                assert_eq!(&now[path], was, "{path} was rewritten");
            }
        }

        let redone = bench.done(true, 1, "redo");
        assert_eq!(held(&seen(&folder)), by_hand, "repository: {repository}");
        assert_eq!(redone.tree_after, undone.tree_before);
        assert_eq!(redone.tree_before, undone.tree_after);
        // And once more, the same way.
        bench.done(false, 1, "undo again");
        assert_eq!(held(&seen(&folder)), expected);
    }
}

/// Work done by hand since the turn on one of its files refuses the whole change.
#[test]
fn a_file_changed_by_hand_since_the_turn_refuses_and_nothing_is_written() {
    type Hand = fn(&Path);
    let hands: [(&str, Hand, &[&str]); 7] = [
        (
            "modified",
            |f| std::fs::write(f.join("a.txt"), "hand").unwrap(),
            &["a.txt"],
        ),
        (
            "deleted",
            |f| std::fs::remove_file(f.join("a.txt")).unwrap(),
            &["a.txt"],
        ),
        (
            "created then modified",
            |f| std::fs::write(f.join("new.txt"), "hand").unwrap(),
            &["new.txt"],
        ),
        (
            "renamed",
            |f| std::fs::rename(f.join("b.txt"), f.join("c.txt")).unwrap(),
            &["b.txt"],
        ),
        (
            "made again",
            |f| std::fs::write(f.join("gone.txt"), "hand").unwrap(),
            &["gone.txt"],
        ),
        (
            "executable",
            |f| {
                let mode = std::fs::Permissions::from_mode(0o755);
                std::fs::set_permissions(f.join("a.txt"), mode).unwrap();
            },
            &["a.txt"],
        ),
        (
            "two of them",
            |f| {
                std::fs::write(f.join("a.txt"), "hand").unwrap();
                std::fs::remove_file(f.join("b.txt")).unwrap();
            },
            &["a.txt", "b.txt"],
        ),
    ];
    for (what, hand, paths) in hands {
        let Some(bench) = bench() else {
            return;
        };
        for name in ["a.txt", "b.txt", "gone.txt"] {
            bench.write(name, "before");
        }
        bench.turn(
            "for n in ('a.txt', 'b.txt', 'new.txt'):\n    Path(n).write_text('turn')\n\
             os.remove('gone.txt')",
        );
        hand(&bench.folder());
        let (code, named) = bench.refused(false, 1);
        assert_eq!(
            (code, named),
            (
                TurnHistoryRefusal::FilesChanged,
                paths.iter().map(|p| p.to_string()).collect()
            ),
            "{what}"
        );
        // The conversation alone still can.
        let kept = bench.ask(false, 1, Some(TurnFiles::Keep), "keep").unwrap();
        assert!(
            matches!(kept, TurnHistoryOutcome::Done(_)),
            "{what}: {kept:?}"
        );
    }
}

/// What the undo wrote is checked the same way before the redo writes over it.
#[test]
fn a_redo_checks_the_files_as_an_undo_does() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write("a.txt", "before");
    bench.turn("Path('a.txt').write_text('turn'); Path('new.txt').write_text('turn')");
    bench.done(false, 1, "undo");
    bench.write("a.txt", "by hand");
    let changed = (TurnHistoryRefusal::FilesChanged, vec!["a.txt".to_owned()]);
    assert_eq!(bench.refused(true, 1), changed);
    bench.write("a.txt", "before");
    bench.write("new.txt", "by hand");
    let changed = (TurnHistoryRefusal::FilesChanged, vec!["new.txt".to_owned()]);
    assert_eq!(bench.refused(true, 1), changed);
    std::fs::remove_file(bench.folder().join("new.txt")).unwrap();
    bench.done(true, 1, "redo");
    let now = seen(&bench.folder());
    assert_eq!(
        (now["a.txt"].0.as_slice(), now["new.txt"].0.as_slice()),
        (&b"turn"[..], &b"turn"[..])
    );
}

/// Without a word about the files, they stay, whatever the direction.
#[test]
fn files_are_only_written_when_the_request_says_so() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write("a.txt", "before");
    bench.turn("Path('a.txt').write_text('turn')");
    let was = seen(&bench.folder());
    for redo in [false, true] {
        let kept = match bench
            .ask(redo, 1, None, if redo { "redo" } else { "undo" })
            .unwrap()
        {
            TurnHistoryOutcome::Done(receipt) => receipt,
            other => panic!("{other:?}"),
        };
        assert_eq!(kept.files, TurnFilesEffect::Kept);
        assert_eq!(seen(&bench.folder()), was);
    }
    // Taken back without its files, put back with them: they are there already.
    bench.ask(false, 1, None, "undo 2").unwrap();
    assert_eq!(bench.done(true, 1, "redo 2").files, TurnFilesEffect::Kept);
    assert_eq!(seen(&bench.folder()), was);
}

/// What a link leads to may be outside the folder: neither read into the change nor written.
#[test]
fn a_link_or_a_second_name_refuses_and_what_it_leads_to_stays() {
    type Hand = fn(&Path, &Path);
    let hands: [(&str, Hand); 4] = [
        ("the file", |folder, outside| {
            std::fs::remove_file(folder.join("dir/a.txt")).unwrap();
            symlink(outside.join("a.txt"), folder.join("dir/a.txt")).unwrap();
        }),
        ("its folder", |folder, outside| {
            std::fs::remove_dir_all(folder.join("dir")).unwrap();
            symlink(outside, folder.join("dir")).unwrap();
        }),
        ("a second name", |folder, outside| {
            std::fs::remove_file(folder.join("dir/a.txt")).unwrap();
            std::fs::hard_link(outside.join("a.txt"), folder.join("dir/a.txt")).unwrap();
        }),
        ("nowhere", |folder, _| {
            std::fs::remove_file(folder.join("dir/a.txt")).unwrap();
            symlink("nowhere", folder.join("dir/a.txt")).unwrap();
        }),
    ];
    for (what, hand) in hands {
        let Some(bench) = bench() else {
            return;
        };
        bench.write("dir/a.txt", "before");
        bench.write("b.txt", "before");
        bench.turn("Path('dir/a.txt').write_text('turn'); Path('b.txt').write_text('turn')");
        let outside = bench.dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        // Exactly what the turn left: only the link tells.
        std::fs::write(outside.join("a.txt"), "turn").unwrap();
        hand(&bench.folder(), &outside);
        let protected = (
            TurnHistoryRefusal::FilesProtected,
            vec!["dir/a.txt".to_owned()],
        );
        assert_eq!(bench.refused(false, 1), protected, "{what}");
        assert_eq!(
            std::fs::read(outside.join("a.txt")).unwrap(),
            b"turn",
            "{what}"
        );
    }
}

/// A turn that changed a file never written back is not half undone.
#[test]
fn a_turn_that_changed_a_protected_file_is_refused_whole() {
    let cases: [(&str, &str, &str); 5] = [
        ("Path('.env').write_text('KEY=turn')", "", ".env"),
        ("Path('conf/.env.local').write_text('KEY=turn')", "", "conf/.env.local"),
        ("os.symlink('a.txt', 'link')", "", "link"),
        ("Path('now.log').write_text('turn')", "*.log\n", "now.log"),
        ("Path('.gitattributes').write_text('*.big filter=lfs\\n'); Path('x.big').write_text('turn')", "", "x.big"),
    ];
    for (code, ignored, path) in cases {
        let Some(bench) = bench() else {
            return;
        };
        bench.write("a.txt", "before");
        bench.write("conf/.env.local", "KEY=before");
        bench.write(".env", "KEY=before");
        bench.turn(&format!("Path('a.txt').write_text('turn'); {code}"));
        if !ignored.is_empty() {
            bench.write(".gitignore", ignored);
        }
        let (refusal, paths) = bench.refused(false, 1);
        assert_eq!(refusal, TurnHistoryRefusal::FilesProtected, "{path}");
        assert_eq!(paths, [path]);
    }
}

/// Ignored files are in no checkpoint: the turn is undone without them.
#[test]
fn an_ignored_private_file_the_turn_changed_stays_as_it_is() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write(".gitignore", ".env\n");
    bench.write(".env", "KEY=before");
    bench.write("a.txt", "before");
    bench.turn("Path('a.txt').write_text('turn'); Path('.env').write_text('KEY=turn')");
    let undone = bench.done(false, 1, "undo");
    assert_eq!(undone.changed_files, ["a.txt"]);
    let now = seen(&bench.folder());
    assert_eq!(
        (now[".env"].0.as_slice(), now["a.txt"].0.as_slice()),
        (&b"KEY=turn"[..], &b"before"[..])
    );
}

/// Stopped after any number of files, each is the old one or the new one; the same request
/// then ends the change, once.
#[test]
fn a_stop_between_two_files_is_finished_by_the_same_request() {
    for files in 0..4 {
        let Some(bench) = bench() else {
            return;
        };
        for name in ["a.txt", "b.txt", "gone.txt"] {
            bench.write(name, "before");
        }
        let before = held(&seen(&bench.folder()));
        bench.turn(
            "for n in ('a.txt', 'b.txt', 'new.txt'):\n    Path(n).write_text('turn')\n\
             os.remove('gone.txt')",
        );
        let after = held(&seen(&bench.folder()));
        let bench = bench.cut(false, 1, files, "undo");
        let half = held(&seen(&bench.folder()));
        let mut moved = 0;
        for path in ["a.txt", "b.txt", "new.txt", "gone.txt"] {
            let now = half.get(path);
            assert!(
                now == before.get(path) || now == after.get(path),
                "{path} is neither"
            );
            moved += usize::from(now == before.get(path));
        }
        assert_eq!(moved, files, "files written before the stop");
        let history = bench.harness.turn_history(TASK, Some("undo")).unwrap();
        assert_eq!(history.receipt, Some(TurnHistoryLookup::Pending));

        // What a stop in the middle of one file leaves beside it.
        let events = bench.harness.journal.task_events(TASK).unwrap();
        let begun = crate::harness::checkpoints::pending_restore(&events).unwrap();
        let backup = begun.payload["backup"].as_str().unwrap();
        bench.write(&temporary(tag(backup), "b.txt"), "hal");

        let settled = match bench
            .ask(false, 1, Some(TurnFiles::Restore), "undo")
            .unwrap()
        {
            TurnHistoryOutcome::Repeated(receipt) => receipt,
            other => panic!("{other:?}"),
        };
        assert!(settled.left.is_empty());
        assert_eq!(settled.turns, Vec::<u32>::new());
        assert_eq!(
            held(&seen(&bench.folder())),
            before,
            "after {files} file(s)"
        );
        assert_eq!(bench.done(true, 1, "redo").turns, [1]);
        assert_eq!(held(&seen(&bench.folder())), after);
    }
}

/// Saved in an editor while the others go back: the change is given up whole, and the
/// conversation with it.
#[test]
fn a_file_saved_during_the_change_brings_the_others_back() {
    let Some(bench) = bench() else {
        return;
    };
    for name in ["a.txt", "b.txt", "gone.txt"] {
        bench.write(name, "before");
    }
    bench.turn(
        "for n in ('a.txt', 'b.txt', 'new.txt'):\n    Path(n).write_text('turn')\n\
         os.remove('gone.txt')",
    );
    let mut expected = held(&seen(&bench.folder()));
    let saved = bench.folder().join("b.txt");
    after_files(2, move || std::fs::write(saved, "by hand").unwrap());
    let refused = match bench
        .ask(false, 1, Some(TurnFiles::Restore), "undo")
        .unwrap()
    {
        TurnHistoryOutcome::Refused(refused) => refused,
        other => panic!("{other:?}"),
    };
    assert_eq!(refused.code, TurnHistoryRefusal::FilesChanged);
    assert_eq!(refused.paths, ["b.txt"]);
    expected.get_mut("b.txt").unwrap().0 = b"by hand".to_vec();
    assert_eq!(held(&seen(&bench.folder())), expected);
    let history = bench.harness.turn_history(TASK, Some("undo")).unwrap();
    assert_eq!(history.receipt, Some(TurnHistoryLookup::None));
    assert_eq!(history.turns, [1]);
    // Settled: the session goes on.
    bench.turn("Path('c.txt').write_text('turn')");
    assert_eq!(bench.done(false, 2, "next").changed_files, ["c.txt"]);
}

/// A file changed by hand between the stop and the restart is not written over: it is named,
/// here and in what the next turn reads.
#[test]
fn a_file_changed_by_hand_after_a_stop_is_left_and_named() {
    let Some(bench) = bench() else {
        return;
    };
    for name in ["a.txt", "b.txt", "c.txt"] {
        bench.write(name, "before");
    }
    bench.turn("for n in ('a.txt', 'b.txt', 'c.txt'):\n    Path(n).write_text('turn')");
    let bench = bench.cut(false, 1, 1, "undo");
    let now = seen(&bench.folder());
    let first = now.iter().find(|(_, file)| file.0 == b"before").unwrap().0;
    let other = ["a.txt", "b.txt"].into_iter().find(|p| p != first).unwrap();
    bench.write(other, "by hand");
    let settled = match bench
        .ask(false, 1, Some(TurnFiles::Restore), "undo")
        .unwrap()
    {
        TurnHistoryOutcome::Repeated(receipt) => receipt,
        other => panic!("{other:?}"),
    };
    assert_eq!(settled.left, [other]);
    assert!(!settled.changed_files.contains(&other.to_owned()));
    let now = seen(&bench.folder());
    assert_eq!(now[other].0, b"by hand");
    assert_eq!(now["c.txt"].0, b"before");
    let events = bench.harness.journal.task_events(TASK).unwrap();
    let edit = events
        .iter()
        .rfind(|e| e.kind == "checkpoint.restored")
        .unwrap();
    assert!(edit.payload["note"].as_str().unwrap().contains(other));
    // The redo is about the others.
    let redone = bench.done(true, 1, "redo");
    assert!(!redone.changed_files.contains(&other.to_owned()));
    assert_eq!(seen(&bench.folder())[other].0, b"by hand");
}

/// Without the state of its end, what the turn did cannot be told from what came since.
#[test]
fn a_turn_without_both_states_keeps_its_files() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write("a.txt", "before");
    bench.turn("Path('a.txt').write_text('turn')");
    assert!(bench.harness.turn_history(TASK, None).unwrap().restorable);
    let db = rusqlite::Connection::open(bench.dir.path().join("data/journal.sqlite3")).unwrap();
    db.execute("DELETE FROM events WHERE kind = 'checkpoint.created'", [])
        .unwrap();
    assert!(!bench.harness.turn_history(TASK, None).unwrap().restorable);
    assert_eq!(
        bench.refused(false, 1),
        (TurnHistoryRefusal::CheckpointMissing, Vec::new())
    );
    let kept = bench.ask(false, 1, Some(TurnFiles::Keep), "keep").unwrap();
    assert!(matches!(kept, TurnHistoryOutcome::Done(_)));
}

/// The checkpoints of a folder hold what every session of it wrote.
#[test]
fn a_file_another_session_changed_during_the_turn_refuses() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write("a.txt", "before");
    bench.write("b.txt", "before");
    let other = || bench.turn_of("other", "Path('b.txt').write_text('other')", None);
    bench.turn_of(
        TASK,
        "Path('a.txt').write_text('turn')",
        Some(Box::new(other)),
    );
    let (code, paths) = bench.refused(false, 1);
    assert_eq!(code, TurnHistoryRefusal::FilesChanged);
    assert!(paths.contains(&"b.txt".to_owned()), "{paths:?}");
    // Before it or after it, the other one takes nothing away.
    bench.turn_of("other", "Path('c.txt').write_text('other')", None);
    bench.turn("Path('d.txt').write_text('turn')");
    bench.turn_of("other", "Path('e.txt').write_text('other')", None);
    assert_eq!(bench.done(false, 2, "undo").changed_files, ["d.txt"]);
}

/// On a volume where both names are one file, git does not see the rename: the content goes
/// back, under the name the turn gave.
#[test]
fn a_file_renamed_by_case_alone_keeps_its_content() {
    let Some(bench) = bench() else {
        return;
    };
    bench.write("Readme.md", "before");
    bench.turn("os.rename('Readme.md', 'README.md'); Path('README.md').write_text('turn')");
    bench.done(false, 1, "undo");
    let read = |name: &str| std::fs::read(bench.folder().join(name)).unwrap();
    assert_eq!(read("Readme.md"), b"before");
    bench.done(true, 1, "redo");
    assert_eq!(read("README.md"), b"turn");
}
