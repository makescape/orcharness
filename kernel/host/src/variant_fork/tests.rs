//! The contract a client is written against, through `dispatch`: a session of four messages,
//! and variants made from its second one. What an engine then reads: `tests/turn_history.rs`.
use crate::rpc::dispatch;
use crate::HarnessHost;
use orcharness_kernel_core::engine::{EngineStep, ScriptedEngine};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_core::Task;
use orcharness_kernel_store::journal::Event;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

const SOURCE: &str = "desk-variant-source";
const FORK: &str = "desk-variant-1";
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

fn git(dir: &Path, args: &[&str]) -> String {
    let done = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}");
    String::from_utf8(done.stdout).unwrap()
}

impl Bench {
    fn data(&self) -> PathBuf {
        self.dir.path().join("data")
    }

    fn harness(&self) -> &orcharness_kernel_core::Harness {
        &self.host.ready_ref().unwrap().harness
    }

    /// Four turns in a worktree, each of which wrote `n.txt` and changed `project.txt`.
    fn source(&self) -> PathBuf {
        let repo = self.dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(repo.join("project.txt"), "project\n").unwrap();
        std::fs::write(repo.join(".gitignore"), "cache/\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        let task = self.harness().create_task(&repo, SOURCE, "HEAD").unwrap();
        self.run(task)
    }

    fn run(&self, mut task: Task) -> PathBuf {
        let harness = self.harness();
        harness.set_mode(&mut task, PermissionMode::Full).unwrap();
        for (n, prompt) in (1..).zip(PROMPTS) {
            let code = format!(
                "from pathlib import Path\nPath('{n}.txt').write_text('{n}')\n\
                 Path('project.txt').write_text('turn {n}')"
            );
            let mut engine = ScriptedEngine::new(vec![
                EngineStep::UseTool {
                    id: format!("write-{n}"),
                    name: "run_code".into(),
                    input: json!({ "code": code }),
                },
                EngineStep::Say {
                    text: format!("Answer to {prompt}"),
                },
                EngineStep::Done,
            ]);
            harness.run_turn(&mut task, prompt, &mut engine).unwrap();
        }
        let folder = task.worktree.path.clone();
        harness.close_task(task).unwrap();
        folder
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        dispatch(&self.host, method, params)
    }

    fn fork(&self, params: Value) -> Value {
        self.call("harness_fork_task", params).unwrap()
    }

    fn receipt(&self, variant: &str) -> Value {
        let params = json!({ "taskId": SOURCE, "variantId": variant });
        self.call("harness_fork_receipt", params).unwrap()
    }

    fn journal(&self, task: &str) -> Vec<Event> {
        self.harness().journal().task_events(task).unwrap()
    }

    fn tasks(&self) -> usize {
        let created = self.harness().journal().kinds_since(0, &["task.created"]);
        created.unwrap().len()
    }

    fn restarted(self) -> Self {
        let Self { dir, host } = self;
        drop(host);
        let host = HarnessHost::open(dir.path().join("data"));
        Self { dir, host }
    }
}

/// `keep` from the second message, with the untracked files named.
fn keep(untracked: Value) -> Value {
    json!({ "taskId": SOURCE, "forkId": FORK, "variantId": "v-1", "anchorTurn": 1,
            "files": "keep", "untracked": untracked })
}

fn from_point(anchor: u32, fork: &str, variant: &str) -> Value {
    json!({ "taskId": SOURCE, "forkId": fork, "variantId": variant, "anchorTurn": anchor,
            "files": "fromPoint" })
}

/// Every file of the folder with its content, `.git` aside.
fn files(folder: &Path) -> BTreeMap<String, String> {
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
                found.insert(name, std::fs::read_to_string(&path).unwrap());
            }
        }
    }
    found
}

/// The variant keeps the first exchange alone, whatever its files: those of now, with the
/// untracked ones named, or those just before the second message. The source keeps its own,
/// its Git state and its conversation.
#[test]
fn a_variant_from_the_second_message_keeps_the_first_exchange_and_the_files_asked() {
    let Some(bench) = bench() else {
        return;
    };
    let source = bench.source();
    std::fs::write(source.join("notes.txt"), "by hand").unwrap();
    std::fs::create_dir(source.join("cache")).unwrap();
    std::fs::write(source.join("cache/ignored"), "x").unwrap();
    let (before, status) = (files(&source), git(&source, &["status", "--porcelain"]));
    let refs = git(&source, &["for-each-ref", "refs/orcharness/checkpoints"]);
    let transcript = |task: &str| serde_json::to_value(bench.host.transcript(task).unwrap());

    let kept = bench.fork(keep(json!(["1.txt", "notes.txt"])));
    assert_eq!(kept["status"], "done", "{kept}");
    assert_eq!(
        (&kept["taskId"], &kept["source"]),
        (&json!(FORK), &json!(SOURCE))
    );
    assert_eq!(kept["prefix"], json!([{ "turn": 1, "prompt": "FIRST" }]));
    assert_eq!(kept["prefixDigest"], super::sha256(r#"[[1,"FIRST"]]"#));
    assert_eq!(kept["files"], "keep");
    assert_eq!(kept["copied"], json!(["1.txt", "notes.txt"]));
    assert_eq!(kept["leftOut"], json!(["2.txt", "3.txt", "4.txt"]));
    assert_eq!(
        (&kept["worktree"], &kept["conversation"]),
        (&json!(true), &json!("recap"))
    );
    let folder = bench.data().join("worktrees").join(FORK);
    let held = files(&folder);
    let names: Vec<&str> = held.keys().map(String::as_str).collect();
    assert_eq!(names, [".gitignore", "1.txt", "notes.txt", "project.txt"]);
    assert_eq!(
        held["project.txt"], "turn 4",
        "tracked files as they are now"
    );
    let tree = git(&folder, &["rev-parse", "HEAD^{tree}"]);
    assert_eq!(kept["treeDigest"], tree.trim());

    let point = bench.fork(from_point(1, "desk-variant-2", "v-2"));
    assert_eq!(point["status"], "done", "{point}");
    assert_eq!(point["prefixDigest"], kept["prefixDigest"]);
    assert_eq!(
        (&point["copied"], &point["leftOut"]),
        (&json!([]), &json!([]))
    );
    let held = files(&bench.data().join("worktrees/desk-variant-2"));
    let names: Vec<&str> = held.keys().map(String::as_str).collect();
    assert_eq!(names, [".gitignore", "1.txt", "project.txt"]);
    assert_eq!(held["project.txt"], "turn 1");

    for (task, told) in [
        (FORK, "copy of the files"),
        ("desk-variant-2", "of that moment"),
    ] {
        let recap = bench.harness().engine_restart_recap(task).unwrap();
        assert!(recap.contains("FIRST") && recap.contains(told), "{recap}");
        for gone in &PROMPTS[1..] {
            assert!(!recap.contains(gone), "{recap}");
        }
        assert!(!transcript(task).unwrap().to_string().contains("SECOND"));
    }
    assert_eq!(files(&source), before);
    assert_eq!(git(&source, &["status", "--porcelain"]), status);
    let now = git(&source, &["for-each-ref", "refs/orcharness/checkpoints"]);
    assert!(now.contains(refs.trim()), "the source's checkpoint stays");
    let history = bench.call("harness_turn_history", json!({ "taskId": SOURCE }));
    assert_eq!(history.unwrap()["turns"], json!([1, 2, 3, 4]));
}

/// Before the first message, the variant has no turn and the files of the start; from the
/// last one kept, the files that turn left.
#[test]
fn a_variant_may_keep_no_turn_or_all_of_them() {
    let Some(bench) = bench() else {
        return;
    };
    bench.source();
    let none = bench.fork(from_point(0, FORK, "none"));
    assert_eq!(
        (&none["status"], &none["prefix"]),
        (&json!("done"), &json!([]))
    );
    let held = files(&bench.data().join("worktrees").join(FORK));
    assert_eq!(held["project.txt"], "project\n");
    let all = bench.fork(from_point(4, "desk-variant-4", "all"));
    assert_eq!(all["prefix"].as_array().unwrap().len(), 4, "{all}");
    let held = files(&bench.data().join("worktrees/desk-variant-4"));
    assert_eq!(held["project.txt"], "turn 4");

    // A turn taken back is no point of the conversation any more.
    let undo = json!({ "taskId": SOURCE, "expectedTurn": 4, "files": "keep" });
    bench.call("harness_undo_turn", undo).unwrap();
    let gone = bench.fork(from_point(4, "desk-variant-5", "gone"));
    assert_eq!(gone["code"], "anchor_unknown", "{gone}");
    let read = bench.receipt("all");
    assert_eq!(read, all, "what was made is told as it was then");
    let last = bench.fork(from_point(3, "desk-variant-5", "last"));
    assert_eq!(last["prefix"].as_array().unwrap().len(), 3);
}

/// The transcripts of both sessions name the message chosen, whose number does not always follow
/// that of the last one kept.
#[test]
fn both_transcripts_name_the_message_the_variant_starts_from() {
    let Some(bench) = bench() else {
        return;
    };
    bench.source();
    for turn in [4, 3] {
        let undo = json!({ "taskId": SOURCE, "expectedTurn": turn, "files": "keep" });
        assert_eq!(
            bench.call("harness_undo_turn", undo).unwrap()["status"],
            "done"
        );
    }
    let mut task = bench.harness().reopen_task(SOURCE).unwrap().task;
    let mut engine = ScriptedEngine::new(vec![EngineStep::Done]);
    bench
        .harness()
        .run_turn(&mut task, "FIFTH", &mut engine)
        .unwrap();
    bench.harness().close_task(task).unwrap();
    for (fork, anchor) in [("desk-gap", 2), ("desk-end", 5)] {
        let made = bench.fork(from_point(anchor, fork, fork));
        assert_eq!(made["status"], "done", "{made}");
    }
    let notices = |task: &str| -> Vec<String> {
        let entries = serde_json::to_value(bench.host.transcript(task).unwrap()).unwrap();
        let entries = entries.as_array().unwrap().clone();
        let blocks = entries
            .iter()
            .flat_map(|entry| entry["content"].as_array().unwrap().clone());
        blocks
            .filter(|block| block["kind"].as_str().is_some_and(|k| k.contains("forked")))
            .map(|block| block["text"].as_str().unwrap().to_owned())
            .collect()
    };
    let at = format!("forked from {SOURCE} at");
    assert_eq!(notices("desk-gap"), [format!("{at} turn 2, before turn 5")]);
    assert_eq!(notices("desk-end"), [format!("{at} turn 5")]);
    assert_eq!(
        notices(SOURCE),
        [
            "forked to desk-gap at turn 2, before turn 5",
            "forked to desk-end at turn 5"
        ]
    );
}

/// Sent twice, once after the host started again: one session, one receipt. Its id on another
/// request is an error, and once the variant is deleted it is not made again.
#[test]
fn the_same_variant_is_made_once_across_a_restart() {
    let Some(bench) = bench() else {
        return;
    };
    let source = bench.source();
    assert_eq!(bench.receipt("v-1"), json!({ "status": "none" }));
    let made = bench.fork(keep(json!([])));
    let (tasks, journal) = (bench.tasks(), bench.journal(SOURCE).len());
    assert_eq!(bench.receipt("v-1"), made);
    // The source moved on since: the variant asked for is the one that was made.
    std::fs::write(source.join("project.txt"), "changed since").unwrap();
    assert_eq!(bench.fork(keep(json!([]))), made);

    let bench = bench.restarted();
    assert_eq!(bench.fork(keep(json!([]))), made);
    assert_eq!(bench.receipt("v-1"), made);
    assert_eq!(
        (bench.tasks(), bench.journal(SOURCE).len()),
        (tasks, journal)
    );

    let error = bench
        .call("harness_fork_task", from_point(1, FORK, "v-1"))
        .unwrap_err();
    assert!(
        error.contains("already used for another request"),
        "{error}"
    );
    let taken = bench.fork(from_point(1, FORK, "v-9"));
    assert_eq!(taken["code"], "task_exists", "{taken}");
    assert_eq!(bench.receipt("v-9")["status"], "none");

    bench
        .call("harness_delete", json!({ "taskId": FORK }))
        .unwrap();
    assert_eq!(bench.receipt("v-1"), json!({ "status": "deleted" }));
    assert_eq!(bench.fork(keep(json!([])))["code"], "variant_deleted");
    assert!(!bench.data().join("worktrees").join(FORK).exists());
}

/// The host stops while the variant is made, before or after its session is journaled: the
/// same request finishes it, and nothing of the first attempt stays beside it.
#[test]
fn a_variant_cut_while_it_was_made_is_finished_by_the_same_request() {
    for cut in ["task.created", "task.forked"] {
        let Some(bench) = bench() else {
            return;
        };
        let source = bench.source();
        // What the source read taints its variant, however late it is finished.
        let read = orcharness_kernel_core::taint::TaintSource::redacted("notes", None);
        let taint = json!({ "source": read, "toolId": null });
        let journal = bench.harness().journal();
        journal
            .append(SOURCE, Some(4), "task.tainted", taint)
            .unwrap();
        let database = rusqlite::Connection::open(bench.data().join("journal.sqlite3")).unwrap();
        database
            .execute_batch(&format!(
                "CREATE TRIGGER stop BEFORE INSERT ON events WHEN NEW.kind = '{cut}'
                 BEGIN SELECT RAISE(FAIL, 'injected stop'); END;"
            ))
            .unwrap();
        let error = bench
            .call("harness_fork_task", keep(json!(["1.txt"])))
            .unwrap_err();
        assert!(error.contains("injected stop"), "{error}");
        database.execute_batch("DROP TRIGGER stop").unwrap();
        let before = files(&source);

        let bench = bench.restarted();
        assert_eq!(
            bench.receipt("v-1"),
            json!({ "status": "pending" }),
            "{cut}"
        );
        let folder = bench.data().join("worktrees").join(FORK);
        if cut == "task.created" {
            // As a stop in the middle of the checkout leaves it.
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("half.txt"), "half").unwrap();
        }
        let made = bench.fork(keep(json!(["1.txt"])));
        assert_eq!(made["status"], "done", "{cut}: {made}");
        assert_eq!(bench.receipt("v-1"), made);
        assert_eq!(bench.tasks(), 2, "the source and one variant");
        let held = files(&folder);
        let names: Vec<&str> = held.keys().map(String::as_str).collect();
        assert_eq!(names, [".gitignore", "1.txt", "project.txt"], "{cut}");
        let tainted = bench.journal(FORK);
        assert!(tainted.iter().any(|event| event.kind == "task.tainted"));
        assert_eq!(files(&source), before);
        assert!(bench.harness().reopen_task(FORK).is_ok());
    }
}

/// A refusal makes nothing: no session, no folder, no word in the journal of the source.
#[test]
fn a_refused_variant_leaves_nothing() {
    let Some(bench) = bench() else {
        return;
    };
    let source = bench.source();
    let journal = bench.journal(SOURCE).len();
    let refused = |params: Value, code: &str| {
        let answer = bench.fork(params);
        assert_eq!(
            (&answer["status"], &answer["code"]),
            (&json!("refused"), &json!(code))
        );
        assert!(!bench.data().join("worktrees").join(FORK).exists());
        assert!(bench.journal(FORK).is_empty());
        assert_eq!(bench.journal(SOURCE).len(), journal);
    };
    refused(from_point(9, FORK, "a"), "anchor_unknown");
    for gone in ["missing.txt", "project.txt", "../repo/project.txt"] {
        refused(keep(json!([gone])), "untracked_changed");
    }
    let held = bench
        .host
        .hold(SOURCE, crate::sessions::Hold::Publish, |_| Ok(()))
        .unwrap();
    refused(from_point(1, FORK, "b"), "busy");
    drop(held);
    for wrong in [
        json!({ "taskId": SOURCE, "forkId": FORK, "variantId": "", "anchorTurn": 1, "files": "keep" }),
        json!({ "taskId": SOURCE, "forkId": SOURCE, "variantId": "c", "anchorTurn": 1, "files": "keep" }),
        json!({ "taskId": SOURCE, "forkId": FORK, "variantId": "c", "anchorTurn": 1,
                "files": "fromPoint", "untracked": ["1.txt"] }),
        json!({ "taskId": SOURCE, "forkId": FORK, "variantId": "c", "checkpoint": "1" }),
        json!({ "taskId": "desk-unknown-1", "forkId": FORK, "variantId": "c", "anchorTurn": 0, "files": "keep" }),
    ] {
        assert!(
            bench.call("harness_fork_task", wrong.clone()).is_err(),
            "{wrong}"
        );
    }

    let events = bench.harness().journal();
    // Another process runs it: its lock says so.
    let lock = bench.data().join("scratch").join(SOURCE).join("turn.lock");
    let lock = std::fs::File::options().write(true).open(lock).unwrap();
    lock.try_lock().unwrap();
    events
        .append(
            SOURCE,
            Some(5),
            "turn.started",
            json!({ "consigne": "FIFTH" }),
        )
        .unwrap();
    let running = bench.fork(from_point(1, FORK, "d"));
    assert_eq!(running["code"], "turn_running", "{running}");
    events
        .append(
            SOURCE,
            Some(5),
            "turn.failed",
            json!({ "error": "stopped" }),
        )
        .unwrap();
    std::fs::rename(&source, bench.dir.path().join("moved")).unwrap();
    let missing = bench.fork(keep(json!([])));
    assert_eq!(missing["code"], "source_missing", "{missing}");
    let status = bench.call("harness_status", Value::Null).unwrap();
    assert_eq!(status["variantForkProtocol"], 1);
}

/// A session without a project gives its files to a folder of the variant's own.
#[test]
fn a_session_folder_is_copied() {
    let Some(bench) = bench() else {
        return;
    };
    let folder = PathBuf::from(bench.host.session_folder(SOURCE).unwrap());
    std::fs::write(folder.join("by-hand.txt"), "mine").unwrap();
    let task = bench.harness().create_task_in_folder(&folder, SOURCE);
    bench.run(task.unwrap());
    let before = files(&folder);
    let made = bench.fork(keep(json!([])));
    assert_eq!(files(&folder), before);
    assert_eq!(
        (&made["status"], &made["worktree"]),
        (&json!("done"), &json!(false))
    );
    assert!(made.get("folder").is_none());
    let copy = bench.data().join("sessions").join(FORK);
    assert_eq!(files(&copy), before, "no Git there: every file goes");
    let point = bench.fork(from_point(1, "desk-variant-2", "v-2"));
    assert_eq!(point["status"], "done", "{point}");
    let held = files(&bench.data().join("sessions/desk-variant-2"));
    let names: Vec<&str> = held.keys().map(String::as_str).collect();
    assert_eq!(names, ["1.txt", "by-hand.txt", "project.txt"]);
}

/// The user's own folder, as the app opens every session: the variant works in a worktree
/// beside the repository, and the answer to its deletion names that worktree when it stays.
/// The rules: `kernel/core/src/harness/checkpoints/copy/tests.rs`.
#[test]
fn a_variant_of_a_session_in_place_is_a_worktree_the_deletion_answers_for() {
    let Some(bench) = bench() else {
        return;
    };
    let root = orcharness_kernel_platform::canonicalize(bench.dir.path()).unwrap();
    let folder = root.join("mine");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("project.txt"), "project\n").unwrap();
    let start = |id: &str| bench.harness().create_task_in_folder(&folder, id);
    bench
        .harness()
        .close_task(start("desk-no-git").unwrap())
        .unwrap();
    let mut params = keep(json!([]));
    params["taskId"] = json!("desk-no-git");
    params["anchorTurn"] = json!(0);
    assert_eq!(bench.fork(params)["code"], "no_repository");
    let read = json!({ "taskId": "desk-no-git", "preview": true });
    let read = bench.call("harness_turn_history", read).unwrap();
    assert_eq!(
        read["preview"]["noVariant"]["code"], "no_repository",
        "{read}"
    );

    let folder = root.join("repo");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("project.txt"), "project\n").unwrap();
    git(&folder, &["init", "-q", "-b", "main"]);
    let mut params = keep(json!([]));
    let task = bench.harness().create_task_in_folder(&folder, SOURCE);
    bench.run(task.unwrap());
    assert_eq!(bench.fork(params.clone())["code"], "no_commit");
    git(&folder, &["add", "project.txt"]);
    git(&folder, &["commit", "-q", "-m", "init"]);
    params["untracked"] = json!(["1.txt"]);
    let status = git(&folder, &["status", "--porcelain"]);
    let made = bench.fork(params.clone());
    let copy = root.join("repo.worktrees").join(format!("kernel-{FORK}"));
    assert_eq!(
        (&made["status"], &made["worktree"]),
        (&json!("done"), &json!(true)),
        "{made}"
    );
    assert_eq!(made["folder"], json!(copy));
    assert_eq!(made["repo"], json!(folder));
    assert_eq!(made["leftOut"], json!(["2.txt", "3.txt", "4.txt"]));
    assert_eq!(git(&folder, &["status", "--porcelain"]), status);
    let sessions = bench.call("harness_sessions", json!({ "limit": 50 }));
    let sessions = sessions.unwrap().to_string();
    assert!(sessions.contains(copy.to_str().unwrap()), "{sessions}");

    let bench = bench.restarted();
    assert_eq!(bench.fork(params), made);
    let delete = |id: &str| {
        bench
            .call("harness_delete", json!({ "taskId": id }))
            .unwrap()
    };
    std::fs::write(copy.join("work.txt"), "work").unwrap();
    let kept = delete(FORK);
    assert_eq!(kept["keptCopy"]["path"], json!(copy), "{kept}");
    let reason = kept["keptCopy"]["reason"].as_str().unwrap();
    assert!(reason.contains("work.txt"), "{reason}");
    assert_eq!(kept["keptCopy"]["code"], "files");
    assert_eq!(kept["keptCopy"]["files"], json!(["work.txt"]));
    assert!(copy.join("work.txt").exists());

    let point = bench.fork(from_point(1, "desk-variant-2", "v-2"));
    let copy = PathBuf::from(point["folder"].as_str().unwrap());
    let held = files(&copy);
    assert_eq!(held["project.txt"], "turn 1");
    let names: Vec<&str> = held.keys().map(String::as_str).collect();
    assert_eq!(names, ["1.txt", "project.txt"]);
    assert_eq!(delete("desk-variant-2"), Value::Null);
    assert!(!copy.exists());
    assert_eq!(delete(SOURCE), Value::Null);
    assert!(folder.join("4.txt").exists());
}
