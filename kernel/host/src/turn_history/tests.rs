//! The contract a client is written against, through `dispatch` on closed tasks: what a
//! scripted engine did in three turns is taken back and put back, once, with its files or
//! without. Open sessions and what each engine then reads: `tests/turn_history.rs`.
use crate::rpc::dispatch;
use crate::HarnessHost;
use orcharness_kernel_core::engine::{EngineStep, ScriptedEngine};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::Task;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const TASK: &str = "desk-turn-history";
const PROMPTS: [&str; 4] = ["FIRST", "SECOND", "THIRD", "FOURTH"];

struct Bench {
    dir: tempfile::TempDir,
    host: HarnessHost,
}

/// `None` once skipped: turns run cells, which need the sandbox and Python.
fn bench() -> Option<Bench> {
    orcharness_kernel_sandbox::testing::backend_or_skip()?;
    orcharness_kernel_python::find_python()?;
    let dir = tempfile::tempdir().unwrap();
    let host = HarnessHost::open(dir.path().join("data"));
    Some(Bench { dir, host })
}

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .status()
        .unwrap();
    assert!(done.success(), "git {args:?}");
}

impl Bench {
    fn repository(&self) -> PathBuf {
        let repo = self.dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("project.txt"), "project\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        repo
    }

    /// A task in a worktree whose turns 1 to `turns` each wrote `n.txt` and `shared.txt`.
    fn worktree_task(&self, turns: usize) -> PathBuf {
        let repo = self.repository();
        let harness = &self.host.ready_ref().unwrap().harness;
        let task = harness.create_task(&repo, TASK, "HEAD").unwrap();
        self.run(task, turns)
    }

    fn run(&self, mut task: Task, turns: usize) -> PathBuf {
        let harness = &self.host.ready_ref().unwrap().harness;
        harness.set_mode(&mut task, PermissionMode::Full).unwrap();
        for n in 1..=turns {
            self.turn(&mut task, n);
        }
        let folder = task.worktree.path.clone();
        harness.close_task(task).unwrap();
        folder
    }

    fn turn(&self, task: &mut Task, n: usize) {
        let code = format!(
            "from pathlib import Path\nPath('{n}.txt').write_text('{n}')\n\
             Path('shared.txt').write_text('turn {n}')"
        );
        let mut engine = ScriptedEngine::new(vec![
            EngineStep::UseTool {
                id: format!("write-{n}"),
                name: "run_code".into(),
                input: json!({ "code": code }),
            },
            EngineStep::Say {
                text: format!("Answer to {}", PROMPTS[n - 1]),
            },
            EngineStep::Done,
        ]);
        let harness = &self.host.ready_ref().unwrap().harness;
        harness.run_turn(task, PROMPTS[n - 1], &mut engine).unwrap();
    }

    /// One more turn, as a message accepted before the click.
    fn one_more(&self, n: usize) {
        let harness = &self.host.ready_ref().unwrap().harness;
        let mut task = harness.reopen_task(TASK).unwrap().task;
        self.turn(&mut task, n);
        harness.close_task(task).unwrap();
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        dispatch(&self.host, method, params)
    }

    fn edit(&self, method: &str, turn: u32, files: &str, key: &str) -> Value {
        let params = json!({ "taskId": TASK, "expectedTurn": turn, "files": files,
                             "idempotencyKey": key });
        self.call(method, params).unwrap()
    }

    fn undo(&self, turn: u32, files: &str, key: &str) -> Value {
        self.edit("harness_undo_turn", turn, files, key)
    }

    fn redo(&self, turn: u32, files: &str, key: &str) -> Value {
        self.edit("harness_redo_turn", turn, files, key)
    }

    fn history(&self, key: Option<&str>) -> Value {
        let params = json!({ "taskId": TASK, "idempotencyKey": key });
        self.call("harness_turn_history", params).unwrap()
    }

    fn preview(&self) -> Value {
        let params = json!({ "taskId": TASK, "preview": true });
        self.call("harness_turn_history", params).unwrap()["preview"].take()
    }

    /// The messages of the conversation a client shows, in order.
    fn messages(&self) -> Vec<String> {
        let entries = self.host.transcript(TASK).unwrap();
        let entries = serde_json::to_value(entries).unwrap();
        entries
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["role"] == "user")
            .flat_map(|entry| entry["content"].as_array().unwrap().clone())
            .filter_map(|block| block["text"].as_str().map(str::to_owned))
            .collect()
    }

    fn journal(&self) -> Vec<orcharness_kernel_store::journal::Event> {
        let harness = &self.host.ready_ref().unwrap().harness;
        harness.journal().task_events(TASK).unwrap()
    }

    /// The application quits and starts again on the same data.
    fn restarted(self) -> Self {
        let Self { dir, host } = self;
        drop(host);
        let host = HarnessHost::open(dir.path().join("data"));
        Self { dir, host }
    }
}

/// Every file of the folder with its content, `.git` aside.
fn files(folder: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut left = vec![folder.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.file_name().is_some_and(|name| name == ".git") {
                continue;
            }
            if path.is_dir() {
                left.push(path);
            } else {
                let name = path.strip_prefix(folder).unwrap().display().to_string();
                found.insert(name, std::fs::read(&path).unwrap());
            }
        }
    }
    found
}

/// Three turns, the last taken back then put back: the same order of messages and the same
/// files, whether the files followed the conversation or not.
#[test]
fn three_turns_undone_then_redone_come_back_in_order_with_the_same_files() {
    for (asked, effect) in [("restore", "restored"), ("keep", "kept")] {
        let Some(bench) = bench() else {
            return;
        };
        let folder = bench.worktree_task(3);
        let (before, order) = (files(&folder), bench.messages());
        assert_eq!(order, PROMPTS[..3]);
        let history = bench.history(None);
        assert_eq!(history["undo"], json!({ "turn": 3, "prompt": "THIRD" }));
        assert_eq!(history["redo"], Value::Null);
        assert_eq!(history["files"], json!(["keep", "restore"]));
        assert_eq!(history["busy"], false);
        assert!(history.get("receipt").is_none());

        let undone = bench.undo(3, asked, "undo-3");
        assert_eq!(undone["status"], "done", "{undone}");
        assert_eq!(undone["action"], "undo");
        assert_eq!(
            (&undone["turn"], &undone["prompt"]),
            (&json!(3), &json!("THIRD"))
        );
        assert_eq!(undone["turns"], json!([1, 2]));
        assert_eq!(undone["files"], effect);
        assert_eq!(undone["conversation"], "recap");
        assert_eq!(bench.messages(), PROMPTS[..2]);
        let harness = &bench.host.ready_ref().unwrap().harness;
        let recap = harness.engine_restart_recap(TASK).unwrap();
        assert!(
            recap.contains("FIRST") && recap.contains("SECOND"),
            "{recap}"
        );
        assert!(!recap.contains("THIRD"), "{recap}");
        if asked == "keep" {
            assert_eq!(files(&folder), before);
            assert_eq!(undone["changedFiles"], json!([]));
            assert_eq!(undone["treeBefore"], undone["treeAfter"]);
            assert!(recap.contains("may hold changes"), "{recap}");
        } else {
            assert!(!folder.join("3.txt").exists());
            assert_eq!(files(&folder)["shared.txt"], b"turn 2");
            assert_eq!(undone["changedFiles"], json!(["3.txt", "shared.txt"]));
            assert_ne!(undone["treeBefore"], undone["treeAfter"]);
        }

        let redone = bench.redo(3, asked, "redo-3");
        assert_eq!(redone["status"], "done", "{redone}");
        assert_eq!(redone["action"], "redo");
        assert_eq!(redone["turns"], json!([1, 2, 3]));
        assert_eq!(redone["files"], effect);
        assert_eq!(redone["treeAfter"], undone["treeBefore"]);
        assert_eq!(files(&folder), before);
        assert_eq!(bench.messages(), order);
        let recap = harness.engine_restart_recap(TASK).unwrap();
        assert!(recap.contains("THIRD"), "{recap}");
        assert!(!recap.contains("took back"), "{recap}");
    }
}

/// A fourth turn accepted before the click: the turn the user saw is no longer the last, so
/// neither the conversation, the files nor the journal move.
#[test]
fn a_turn_accepted_before_the_click_refuses_the_undo() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(3);
    bench.one_more(4);
    let (before, journal) = (files(&folder), bench.journal().len());
    for asked in ["keep", "restore"] {
        let refused = bench.undo(3, asked, "late");
        assert_eq!(refused["status"], "refused", "{refused}");
        assert_eq!(refused["code"], "top_changed");
        assert_eq!(refused["top"], 4);
        assert!(refused["reason"].as_str().unwrap().contains("turn 4"));
    }
    assert_eq!(files(&folder), before);
    assert_eq!(bench.journal().len(), journal);
    assert_eq!(bench.messages(), PROMPTS);
    assert_eq!(
        bench.history(Some("late"))["receipt"],
        json!({ "status": "none" })
    );
    // A refused request is not used up: the same one may succeed once it is right.
    assert_eq!(bench.undo(4, "keep", "right")["status"], "done");
    assert_eq!(bench.undo(3, "keep", "late")["status"], "done");
}

/// The files kept at each step while the user goes back two turns, then sends a message: the
/// turns taken back can no longer be put back, and the next undo skips them.
#[test]
fn two_turns_are_undone_in_a_row_and_a_new_message_ends_the_redo() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(3);
    assert_eq!(bench.undo(3, "keep", "a")["turns"], json!([1, 2]));
    let second = bench.undo(2, "restore", "b");
    assert_eq!(second["turns"], json!([1]));
    // The files of turn 3 were kept: they go with those of turn 2.
    assert!(!folder.join("3.txt").exists() && !folder.join("2.txt").exists());
    assert!(folder.join("1.txt").exists());
    let wrong = bench.redo(3, "keep", "c");
    assert_eq!(
        (&wrong["code"], &wrong["top"]),
        (&json!("top_changed"), &json!(2))
    );
    let back = bench.redo(2, "restore", "c");
    assert_eq!(back["treeAfter"], second["treeBefore"]);
    assert!(folder.join("3.txt").exists());

    bench.one_more(4);
    let expired = bench.redo(3, "keep", "d");
    assert_eq!(expired["code"], "redo_expired", "{expired}");
    assert_eq!(expired["top"], Value::Null);
    let history = bench.history(None);
    assert_eq!(history["turns"], json!([1, 2, 4]));
    assert_eq!(history["redo"], Value::Null);
    assert_eq!(bench.undo(4, "keep", "e")["turns"], json!([1, 2]));
    let undo = &bench.history(None)["undo"];
    assert_eq!(undo["turn"], 2, "turn 3 stays out");
}

/// Two turns taken back both come back, one by one and in order, as long as no message is sent.
#[test]
fn two_turns_undone_are_both_put_back_one_by_one() {
    for asked in ["keep", "restore"] {
        let Some(bench) = bench() else {
            return;
        };
        let folder = bench.worktree_task(4);
        let before = files(&folder);
        assert_eq!(bench.undo(4, asked, "a")["status"], "done");
        assert_eq!(bench.undo(3, asked, "b")["status"], "done");
        let bench = bench.restarted();
        for (turn, turns) in [(3, json!([1, 2, 3])), (4, json!([1, 2, 3, 4]))] {
            assert_eq!(bench.history(None)["redo"]["turn"], turn);
            let redone = bench.redo(turn, asked, &format!("redo-{turn}"));
            assert_eq!(redone["turns"], turns, "{redone}");
        }
        assert_eq!(files(&folder), before);
        assert_eq!(bench.messages(), PROMPTS[..4]);
        assert_eq!(bench.history(None)["redo"], Value::Null);
    }
}

/// The answer lost, the same request gives the same receipt and does nothing again, even
/// after the history moved on and after the host started again; `harness_turn_history` reads
/// it too. The key on another request is an error.
#[test]
fn a_lost_answer_is_read_back_and_never_done_twice() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(3);
    assert_eq!(
        bench.history(Some("k"))["receipt"],
        json!({ "status": "none" })
    );
    let done = bench.undo(3, "restore", "k");
    let (journal, after) = (bench.journal().len(), files(&folder));
    assert_eq!(bench.undo(3, "restore", "k"), done);
    assert_eq!(bench.history(Some("k"))["receipt"], done);
    assert_eq!(bench.journal().len(), journal, "nothing was done again");

    let bench = bench.restarted();
    assert_eq!(bench.history(Some("k"))["receipt"], done);
    assert_eq!(bench.undo(3, "restore", "k"), done);
    assert_eq!((bench.journal().len(), files(&folder)), (journal, after));

    let params = json!({ "taskId": TASK, "expectedTurn": 2, "idempotencyKey": "k" });
    for method in ["harness_undo_turn", "harness_redo_turn"] {
        let error = bench.call(method, params.clone()).unwrap_err();
        assert!(
            error.contains("already used for another request"),
            "{error}"
        );
    }
    // Put back since: the receipt still says what that request did.
    bench.redo(3, "restore", "back");
    assert_eq!(bench.undo(3, "restore", "k"), done);
    assert_eq!(bench.history(None)["turns"], json!([1, 2, 3]));
    // Without a key, the last turn is named again, and taken back again.
    let bare = json!({ "taskId": TASK, "expectedTurn": 3 });
    let undone = bench.call("harness_undo_turn", bare.clone()).unwrap();
    assert_eq!(
        undone["files"], "restored",
        "the default is that of taskId alone"
    );
    let again = bench.call("harness_undo_turn", bare).unwrap();
    assert_eq!(again["code"], "top_changed");
}

/// The host stops once Git moved the files and before the journal says so: the request is
/// pending, and sent again to the next host, it finds its own effect rather than a second one.
#[test]
fn a_host_stopped_during_the_change_settles_it_with_the_same_request() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(3);
    let journal = bench.dir.path().join("data/journal.sqlite3");
    let database = rusqlite::Connection::open(journal).unwrap();
    database
        .execute_batch(
            "CREATE TRIGGER stop BEFORE INSERT ON events WHEN NEW.kind = 'checkpoint.restored'
             BEGIN SELECT RAISE(FAIL, 'injected stop'); END;",
        )
        .unwrap();
    let params = json!({ "taskId": TASK, "expectedTurn": 3, "files": "restore",
                         "idempotencyKey": "cut" });
    let error = bench.call("harness_undo_turn", params.clone()).unwrap_err();
    assert!(error.contains("injected stop"), "{error}");
    assert!(!folder.join("3.txt").exists(), "Git was done");
    database.execute_batch("DROP TRIGGER stop").unwrap();

    let bench = bench.restarted();
    let pending = bench.history(Some("cut"));
    assert_eq!(pending["receipt"], json!({ "status": "pending" }));
    let settled = bench.call("harness_undo_turn", params).unwrap();
    assert_eq!(settled["status"], "done", "{settled}");
    assert_eq!(settled["changedFiles"], json!(["3.txt", "shared.txt"]));
    assert_eq!(bench.history(Some("cut"))["receipt"], settled);
    let restored = bench.journal();
    let edits = restored.iter().filter(|e| e.kind == "checkpoint.restored");
    assert_eq!(edits.count(), 1);
    assert_eq!(bench.messages(), PROMPTS[..2]);
    let redone = bench.redo(3, "restore", "back");
    assert_eq!(redone["treeAfter"], settled["treeBefore"]);
}

/// The user's own folder, as the app opens every session: written only when the request says
/// so, only as the turn left it. The rules file by file: `checkpoints/in_place/tests.rs`.
#[test]
fn the_users_own_folder_is_written_only_when_asked_and_as_the_turn_left_it() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.repository();
    let folder = orcharness_kernel_platform::canonicalize(&folder).unwrap();
    std::fs::write(folder.join("notes.txt"), "mine").unwrap();
    let harness = &bench.host.ready_ref().unwrap().harness;
    let task = harness.create_task_in_folder(&folder, TASK).unwrap();
    bench.run(task, 2);
    let left = files(&folder);
    assert_eq!(bench.history(None)["files"], json!(["keep", "restore"]));

    let preview = bench.preview();
    let of_the_turn = json!({ "refused": null, "moreFiles": 0, "files": [
        { "path": "2.txt", "effect": "removed" }, { "path": "shared.txt", "effect": "rewritten" },
    ] });
    assert_eq!(preview["undo"], of_the_turn);
    assert_eq!(preview["redo"], Value::Null);
    assert_eq!(preview["noVariant"], Value::Null);
    assert_eq!(
        preview["untracked"],
        json!(["1.txt", "2.txt", "notes.txt", "shared.txt"])
    );
    assert!(bench.history(None).get("preview").is_none());

    std::fs::write(folder.join("shared.txt"), "edited by hand").unwrap();
    std::fs::write(folder.join("new.txt"), "created by hand").unwrap();
    let by_hand = files(&folder);
    let told = &bench.preview()["undo"];
    assert_eq!(told["refused"]["code"], "files_changed", "{told}");
    assert_eq!(told["refused"]["paths"], json!(["shared.txt"]));
    assert_eq!(told["files"], json!([]));
    let refused = bench.undo(2, "restore", "changed");
    assert_eq!(
        (&refused["status"], &refused["code"], &refused["paths"]),
        (
            &json!("refused"),
            &json!("files_changed"),
            &json!(["shared.txt"])
        )
    );
    assert_eq!(refused["top"], 2);
    assert_eq!(files(&folder), by_hand);
    assert_eq!(bench.messages(), PROMPTS[..2]);
    // A refusal leaves its key free.
    assert_eq!(bench.history(Some("changed"))["receipt"]["status"], "none");

    // Without `files`, both ways, nothing is written.
    for (method, turns) in [
        ("harness_undo_turn", json!([1])),
        ("harness_redo_turn", json!([1, 2])),
    ] {
        let done = bench.call(method, json!({ "taskId": TASK, "expectedTurn": 2 }));
        let done = done.unwrap();
        assert_eq!((&done["files"], &done["turns"]), (&json!("kept"), &turns));
        assert_eq!(files(&folder), by_hand);
    }

    std::fs::write(folder.join("shared.txt"), "turn 2").unwrap();
    let undone = bench.undo(2, "restore", "u");
    assert_eq!(undone["files"], "restored", "{undone}");
    assert_eq!(undone["changedFiles"], json!(["2.txt", "shared.txt"]));
    assert!(undone.get("notRestored").is_none());
    let redo = &bench.preview()["redo"]["files"];
    assert_eq!(redo[0], json!({ "path": "2.txt", "effect": "created" }));
    let now = files(&folder);
    assert_eq!(now["shared.txt"], b"turn 1");
    assert_eq!(now["new.txt"], b"created by hand");
    assert!(!now.contains_key("2.txt"));
    let bench = bench.restarted();
    assert_eq!(bench.redo(2, "restore", "r")["files"], "restored");
    std::fs::remove_file(folder.join("new.txt")).unwrap();
    assert_eq!(files(&folder), left);
}

/// In a copy the harness made, the whole folder goes back: the preview names what was changed
/// by hand since too, and writes nothing.
#[test]
fn a_preview_in_a_worktree_names_everything_that_would_go_back() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(2);
    std::fs::write(folder.join("by hand.txt"), "mine").unwrap();
    let before = files(&folder);
    let journal = bench.journal().len();
    let preview = bench.preview();
    assert_eq!(files(&folder), before);
    assert_eq!(bench.journal().len(), journal);
    let effects: Vec<_> = preview["undo"]["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| {
            (
                file["path"].as_str().unwrap(),
                file["effect"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        effects,
        [
            ("2.txt", "removed"),
            ("by hand.txt", "removed"),
            ("shared.txt", "rewritten")
        ]
    );
    let untracked = json!(["1.txt", "2.txt", "by hand.txt", "shared.txt"]);
    assert_eq!(preview["untracked"], untracked);
    let undone = bench.undo(2, "restore", "u");
    let changed = undone["changedFiles"].as_array().unwrap();
    assert_eq!(
        changed.len(),
        effects.len(),
        "what was told is what was done"
    );
}

/// A session without a project works in a folder the harness made: its files follow.
#[test]
fn a_session_without_a_project_restores_its_own_folder() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = PathBuf::from(bench.host.session_folder(TASK).unwrap());
    let harness = &bench.host.ready_ref().unwrap().harness;
    let task = harness.create_task_in_folder(&folder, TASK).unwrap();
    bench.run(task, 2);
    let before = files(&folder);
    assert_eq!(bench.history(None)["files"], json!(["keep", "restore"]));
    assert_eq!(bench.undo(2, "restore", "u")["files"], "restored");
    assert!(!folder.join("2.txt").exists());
    bench.redo(2, "restore", "r");
    assert_eq!(files(&folder), before);
}

/// The last turn is the last one the user saw, however it ended: undoing past a failed turn
/// would take back a turn above it.
#[test]
fn a_failed_turn_is_the_last_turn_and_an_unfinished_or_waiting_one_refuses() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(2);
    let journal = bench.host.ready_ref().unwrap().harness.journal();
    let add = |turn: Option<u32>, kind: &str, payload: Value| {
        journal.append(TASK, turn, kind, payload).unwrap();
    };
    let base = bench.journal();
    let last = base
        .iter()
        .rfind(|e| e.kind == "checkpoint.created")
        .unwrap();
    add(
        Some(3),
        "checkpoint.before_turn",
        json!({ "commit": last.payload["commit"] }),
    );
    add(Some(3), "turn.started", json!({ "consigne": "FAILED" }));
    // Another process runs it: its lock says so.
    let lock = bench
        .dir
        .path()
        .join("data/scratch")
        .join(TASK)
        .join("turn.lock");
    let lock = std::fs::File::options().write(true).open(lock).unwrap();
    lock.try_lock().unwrap();
    let running = bench.undo(3, "keep", "a");
    assert_eq!(running["code"], "turn_running", "{running}");
    assert_eq!(running["top"], 3);
    assert_eq!(bench.history(None)["busy"], true);
    lock.unlock().unwrap();
    assert_eq!(bench.history(None)["busy"], false);
    add(Some(3), "turn.failed", json!({ "error": "stopped" }));
    std::fs::write(folder.join("half.txt"), "half").unwrap();

    let above = bench.undo(2, "restore", "b");
    assert_eq!(
        (&above["code"], &above["top"]),
        (&json!("top_changed"), &json!(3))
    );

    // Accepted before the host stopped, not played yet: it comes after turn 3.
    add(
        None,
        "turn.queued_by_user",
        json!({ "admissionId": "ab12", "consigne": "waits" }),
    );
    let waiting = bench.undo(3, "keep", "c");
    assert_eq!(waiting["code"], "turn_running", "{waiting}");
    assert!(waiting["reason"].as_str().unwrap().contains("waits"));
    add(
        None,
        "turn.admission_failed",
        json!({ "admissionId": "ab12" }),
    );

    let undone = bench.undo(3, "restore", "d");
    assert_eq!(
        (&undone["status"], &undone["prompt"]),
        (&json!("done"), &json!("FAILED"))
    );
    assert_eq!(undone["changedFiles"], json!(["half.txt"]));
    assert!(!folder.join("half.txt").exists());
    assert_eq!(bench.messages(), PROMPTS[..2]);
}

/// A stop of the host cut the turn before its message reached the engine: the turn is taken
/// back, and the message with it, which a session opened again would have sent. One that waits
/// behind it still refuses.
#[test]
fn a_turn_cut_by_a_stop_is_taken_back_with_its_message() {
    for waits in [false, true] {
        let Some(bench) = bench() else {
            return;
        };
        let folder = bench.worktree_task(2);
        let harness = &bench.host.ready_ref().unwrap().harness;
        let add = |turn: Option<u32>, kind: &str, payload: Value| {
            harness.journal().append(TASK, turn, kind, payload).unwrap();
        };
        let message = |id: &str| {
            json!({ "admissionId": id, "consigne": id, "attachments": [], "runtime": null,
                    "review": null, "requestReview": false, "permissionMode": null,
                    "model": null })
        };
        add(None, "turn.queued_by_user", message("cut"));
        let started = json!({ "consigne": "cut", "admissionId": "cut", "admissionPending": true });
        add(Some(3), "turn.started", started);
        if waits {
            add(None, "turn.queued_by_user", message("next"));
        }
        std::fs::write(folder.join("half.txt"), "half").unwrap();
        let bench = bench.restarted();
        assert_eq!(bench.history(None)["busy"], waits);
        let undone = bench.undo(3, "restore", "a");
        let ready = bench.host.ready_ref().unwrap();
        let queue = crate::session::queue::Queue {
            harness: std::sync::Arc::clone(&ready.harness),
            dir: ready.data_dir.clone(),
        };
        let sent_again = queue.recover(TASK).unwrap().len();
        if waits {
            assert_eq!(sent_again, 2);
            assert_eq!(undone["code"], "turn_running", "{undone}");
            assert!(undone["reason"].as_str().unwrap().contains("waits"));
            assert!(folder.join("half.txt").exists());
            continue;
        }
        assert_eq!(undone["status"], "done", "{undone}");
        assert_eq!(undone["turns"], json!([1, 2]));
        assert!(!folder.join("half.txt").exists());
        assert_eq!(sent_again, 0);
        let kinds: Vec<_> = bench.journal().into_iter().map(|e| e.kind).collect();
        assert!(kinds.contains(&"turn.interrupted".to_owned()));
        assert_eq!(bench.redo(3, "restore", "b")["turns"], json!([1, 2, 3]));
        assert!(folder.join("half.txt").exists());
    }
}

/// The files of the point gone from Git, they can still be kept as they are.
#[test]
fn a_lost_checkpoint_refuses_the_restore_alone() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = bench.worktree_task(1);
    let journal = bench.host.ready_ref().unwrap().harness.journal();
    for (kind, payload) in [
        (
            "checkpoint.before_turn",
            json!({ "commit": "0123456789abcdef0123456789abcdef01234567" }),
        ),
        ("turn.started", json!({ "consigne": "SECOND" })),
        ("turn.finished", json!({})),
    ] {
        journal.append(TASK, Some(2), kind, payload).unwrap();
    }
    let before = files(&folder);
    let refused = bench.undo(2, "restore", "a");
    assert_eq!(refused["code"], "checkpoint_missing", "{refused}");
    assert_eq!(bench.messages(), PROMPTS[..2]);
    assert_eq!(bench.undo(2, "keep", "b")["status"], "done");
    assert_eq!(files(&folder), before);
}

/// Held for something else, the task is busy: an answer, since nothing was done. A client of
/// `turnEditProtocol` keeps its call, its answer and its errors.
#[test]
fn a_held_task_is_busy_and_the_former_call_is_unchanged() {
    use crate::sessions::Hold;
    let Some(bench) = bench() else {
        return;
    };
    bench.worktree_task(2);
    let held = bench.host.hold(TASK, Hold::Publish, |_| Ok(())).unwrap();
    let busy = bench.undo(2, "keep", "a");
    assert_eq!(
        (&busy["status"], &busy["code"]),
        (&json!("refused"), &json!("busy"))
    );
    assert_eq!(bench.history(Some("a"))["busy"], true);
    assert_eq!(bench.history(Some("a"))["receipt"]["status"], "none");
    let former = bench.call("harness_undo_turn", json!({ "taskId": TASK }));
    assert!(former.is_err(), "{former:?}");
    drop(held);
    // While the change itself holds it, a request not journaled yet may still be done.
    let held = bench.host.hold(TASK, Hold::Restore, |_| Ok(())).unwrap();
    assert_eq!(bench.history(Some("a"))["receipt"]["status"], "pending");
    drop(held);

    let error = bench
        .call(
            "harness_undo_turn",
            json!({ "taskId": TASK, "files": "keep" }),
        )
        .unwrap_err();
    assert!(error.contains("unknown field"), "{error}");
    let former = bench
        .call("harness_undo_turn", json!({ "taskId": TASK }))
        .unwrap();
    assert_eq!(former, json!({ "turn": 2, "prompt": "SECOND" }));
    // Both read one history: what one takes back, the other puts back.
    assert_eq!(bench.redo(2, "restore", "b")["turns"], json!([1, 2]));
    assert_eq!(bench.undo(2, "keep", "c")["turns"], json!([1]));
    let former = bench
        .call("harness_redo_turn", json!({ "taskId": TASK }))
        .unwrap();
    assert_eq!(former, json!({ "turn": 2, "prompt": "SECOND" }));
    for (task, key) in [("desk-unknown-1", "k"), (TASK, "")] {
        let params = json!({ "taskId": task, "idempotencyKey": key });
        assert!(bench.call("harness_turn_history", params).is_err());
    }
}

#[test]
fn the_status_names_the_protocol_and_what_each_engine_reads() {
    let Some(bench) = bench() else {
        return;
    };
    let status = bench.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["turnHistoryProtocol"], 1);
    assert_eq!(status["turnEditProtocol"], 1);
    let engines = status["turnHistoryEngines"].as_array().unwrap();
    for engine in ["codex", "claude", "openrouter", "grok", "opencode"] {
        let expected = json!({ "engine": engine, "conversation": "recap" });
        assert!(engines.contains(&expected), "{engine}: {engines:?}");
    }
    assert!(!engines.iter().any(|entry| entry["engine"] == "agy"));
}
