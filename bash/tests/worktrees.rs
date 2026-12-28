//! Sessions in a worktree of their own, on the real daemon: one that Git takes long to make holds
//! nobody but its own session, and what a session commits stays in its changes.

mod machine;

use machine::{Link, Trial, program, until};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// An answer that waits for nothing, on a busy machine.
const SOON: Duration = Duration::from_secs(20);

fn git(trial: &Trial, args: &[&str]) -> String {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .current_dir(trial.0.join("project"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

/// A repository with a commit, and a `git` that makes a worktree, says so (`placing`) and comes
/// back only once `go` is there, or after 40 s: with that worktree as Git has it meanwhile, locked.
fn slow(scenario: Value) -> Trial {
    let trial = Trial::new(scenario);
    fs::write(trial.0.join("project/kept.txt"), "one\n").unwrap();
    git(&trial, &["init", "-q"]);
    git(&trial, &["add", "."]);
    git(&trial, &["commit", "-qm", "Initial"]);
    let real = Command::new("which").arg("git").output().unwrap().stdout;
    fs::create_dir(trial.0.join("bin")).unwrap();
    program(
        &trial.0.join("bin/git"),
        &format!(
            "#!/bin/sh\ncase \"$*\" in *'worktree add'*) {git} \"$@\" || exit 1\n\
             lock=$(ls -d '{root}'/project/.git/worktrees/*/)locked; echo initializing > \"$lock\"\n\
             touch '{root}/placing'; n=0\n\
             while [ ! -e '{root}/go' ] && [ $n -lt 400 ]; do sleep 0.1; n=$((n + 1)); done\n\
             rm -f \"$lock\"; exit 0;; esac\nexec {git} \"$@\"\n",
            git = String::from_utf8(real).unwrap().trim(),
            root = trial.0.display()
        ),
    );
    trial
}

fn path(trial: &Trial) -> std::ffi::OsString {
    let inherited = std::env::var_os("PATH").unwrap();
    let path = std::iter::once(trial.0.join("bin")).chain(std::env::split_paths(&inherited));
    std::env::join_paths(path).unwrap()
}

fn attach(trial: &Trial) -> Link {
    trial.attach_with(|command| {
        command.env("PATH", path(trial));
    })
}

/// The first message of the session `t`, in a worktree, under a key.
fn apart(trial: &Trial) -> Value {
    let mut start = trial.first("Go");
    start["placement"] = json!("worktree");
    start["idempotencyKey"] = json!("slot");
    start
}

/// Asks for it, until Git makes the worktree: the id of the request.
fn placing(link: &mut Link, trial: &Trial) -> u64 {
    link.ask("harness_start", apart(trial));
    until("no worktree was asked for", || {
        trial.0.join("placing").exists()
    });
    link.id
}

/// The answer to the request `id`, the next one: a start is answered before what waited for it.
fn answer(link: &mut Link, id: u64) -> Value {
    loop {
        let line = link.line();
        if line["event"].is_null() {
            assert_eq!(line["id"], id, "{line}");
            return line;
        }
    }
}

fn admission(link: &mut Link) -> (Value, Value) {
    let read = link.call("harness_start_admission", json!({"idempotencyKey": "slot"}));
    (read["state"].clone(), read["turnStarted"].clone())
}

fn done(steps: usize) -> Value {
    let mut scenario = json!({});
    for n in 1..=steps {
        let name = match n {
            1 => "steps".to_owned(),
            n => format!("steps{n}"),
        };
        scenario[name] = json!([{"text": "Done."}]);
    }
    scenario
}

/// Nothing of a session that was not made stays: in the project, beside it, in the data.
fn nothing_left(trial: &Trial) {
    assert!(!trial.0.join("project.worktrees").exists());
    assert_eq!(git(trial, &["worktree", "list"]).lines().count(), 1);
    let known = fs::read_dir(trial.0.join("project/.git/worktrees"));
    assert_eq!(known.into_iter().flatten().count(), 0);
    let folders = fs::read_dir(trial.data()).unwrap().flatten();
    let folders = folders.map(|entry| entry.path());
    // The place of the settings that Git reads (`changes::settings`), empty once it has ended.
    let (settings, others): (Vec<_>, Vec<_>) = folders
        .filter(|path| path.is_dir())
        .partition(|path| path.ends_with("git"));
    assert_eq!(others, Vec::<std::path::PathBuf>::new());
    let settings = settings.iter().flat_map(|dir| fs::read_dir(dir).unwrap());
    assert_eq!(settings.count(), 0);
}

#[test]
fn a_worktree_that_takes_long_holds_only_the_calls_of_its_session() {
    let trial = slow(done(2));
    let mut link = attach(&trial);
    link.call("harness_status", Value::Null);
    let start = placing(&mut link, &trial);
    let asked = Instant::now();
    // The same client, then another one: what they ask of the harness and of other sessions.
    link.call("harness_status", Value::Null);
    assert_eq!(admission(&mut link), (json!("starting"), json!(false)));
    let changes = link.call("harness_changes", json!({"taskId": "t"}));
    assert_eq!(changes["state"], "starting", "{changes}");
    let mut other = attach(&trial);
    let mut second = trial.first("Here");
    second["taskId"] = json!("u");
    other.call("harness_start", second);
    other.idle();
    let thread = other.call("harness_transcript", json!({"taskId": "u"}));
    assert!(thread.to_string().contains("Done."), "{thread}");
    assert!(
        link.refused("server_shutdown", Value::Null)
            .contains("running turn")
    );
    assert!(asked.elapsed() < SOON, "held for {:?}", asked.elapsed());
    assert!(!trial.0.join("go").exists());
    // What is asked of the session itself, without waiting for the answer, finds it there.
    link.ask("harness_session_folder", json!({"taskId": "t"}));
    let folder = link.id;
    File::create(trial.0.join("go")).unwrap();
    // In the order they come, the session's first.
    let first = answer(&mut link, start);
    assert_eq!(
        first["result"],
        json!({"taskId": "t","conversationHistoryRevision":0}),
        "{first}"
    );
    let folder = answer(&mut link, folder)["result"].clone();
    assert!(
        folder.as_str().unwrap().contains("project.worktrees/bash-"),
        "{folder}"
    );
    until("the turn did not end", || {
        admission(&mut link).0 == "started"
    });
    link.idle();
}

#[test]
fn the_same_start_from_two_clients_makes_one_worktree() {
    let trial = slow(done(1));
    let (mut link, mut other) = (attach(&trial), attach(&trial));
    other.call("server_version", Value::Null);
    let start = placing(&mut link, &trial);
    other.ask("harness_start", apart(&trial));
    // Another key for the same session, and the same one again: both wait to know.
    link.ask("harness_start", trial.first("Else"));
    let refused = link.id;
    std::thread::sleep(Duration::from_millis(300));
    File::create(trial.0.join("go")).unwrap();
    let expected = json!({"taskId": "t","conversationHistoryRevision":0});
    let again = other.id;
    assert_eq!(answer(&mut other, again)["result"], expected);
    assert_eq!(answer(&mut link, start)["result"], expected);
    let error = answer(&mut link, refused)["error"].clone();
    assert!(
        error.as_str().unwrap().contains("already exists"),
        "{error}"
    );
    link.idle();
    assert_eq!(link.turns(), 1);
    assert_eq!(git(&trial, &["worktree", "list"]).lines().count(), 2);
}

/// Asked while the worktree is made, a Stop finds the session: its message is in the thread, with
/// a turn that was interrupted, and the session goes on.
#[test]
fn a_stop_during_the_worktree_interrupts_the_first_turn() {
    // Whether the first message reached the engine or not, the next one plays the same.
    let steps = json!([{"command": "test -e go-on || sleep 30"}, {"text": "Now."}]);
    let trial = slow(json!({"steps": steps, "steps2": steps}));
    let mut link = attach(&trial);
    link.call("server_version", Value::Null);
    let start = placing(&mut link, &trial);
    link.ask("harness_stop", json!({"taskId": "t"}));
    let stop = link.id;
    File::create(trial.0.join("go")).unwrap();
    let asked = Instant::now();
    assert!(answer(&mut link, start)["error"].is_null());
    assert_eq!(answer(&mut link, stop)["result"], true);
    assert!(
        asked.elapsed() < Duration::from_secs(6),
        "{:?}",
        asked.elapsed()
    );
    let thread = link.thread().join("\n");
    assert!(
        thread.contains("Go") && thread.contains("Bash turn interrupted."),
        "{thread}"
    );
    assert!(!thread.contains("Now."), "{thread}");
    let folder = link.call("harness_session_folder", json!({"taskId": "t"}));
    File::create(Path::new(folder.as_str().unwrap()).join("go-on")).unwrap();
    link.call("harness_send", trial.message("Again"));
    link.idle();
    assert!(link.thread().join("\n").contains("Now."));
}

#[test]
fn a_session_deleted_during_its_worktree_leaves_nothing_and_never_starts() {
    let trial = slow(done(1));
    let mut link = attach(&trial);
    link.call("server_version", Value::Null);
    let start = placing(&mut link, &trial);
    let asked = Instant::now();
    link.ask("harness_delete", json!({"taskId": "t"}));
    let delete = link.id;
    let error = answer(&mut link, start)["error"].clone();
    assert!(error.as_str().unwrap().contains("was deleted"), "{error}");
    let deleted = answer(&mut link, delete);
    assert!(
        deleted["error"].is_null() && deleted["result"].is_null(),
        "{deleted}"
    );
    assert!(asked.elapsed() < SOON, "{:?}", asked.elapsed());
    nothing_left(&trial);
    assert_eq!(admission(&mut link), (json!("deleted"), json!(false)));
    assert_eq!(link.call("subscribe", Value::Null)["tasks"], json!([]));
    assert!(!trial.0.join("log.jsonl").exists(), "its engine started");
    // The name is free, under another key.
    File::create(trial.0.join("go")).unwrap();
    let mut again = apart(&trial);
    again["idempotencyKey"] = json!("slot-2");
    link.call("harness_start", again);
    link.idle();
}

/// The one client of a daemon on its standard streams quits: the daemon does not wait for Git.
#[test]
fn a_client_that_quits_during_the_worktree_leaves_an_interrupted_start() {
    let trial = slow(done(1));
    let data = trial.data();
    let run = |request: Value, ready: &dyn Fn()| {
        let mut daemon = trial
            .command(&["--data", data.to_str().unwrap(), "--stdio"])
            .env("PATH", path(&trial))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(daemon.stdin.as_mut().unwrap(), "{request}").unwrap();
        ready();
        let quit = Instant::now();
        let output = daemon.wait_with_output().unwrap();
        assert!(output.status.success());
        assert!(quit.elapsed() < SOON, "{:?}", quit.elapsed());
        let line = String::from_utf8(output.stdout).unwrap();
        serde_json::from_str::<Value>(line.lines().next().unwrap()).unwrap()
    };
    let start = json!({"id": 1, "method": "harness_start", "params": apart(&trial)});
    let started = run(start, &|| {
        until("no worktree was asked for", || {
            trial.0.join("placing").exists()
        });
    });
    let error = started["error"].as_str().unwrap();
    assert!(error.contains("shutting down"), "{error}");
    nothing_left(&trial);
    let read = json!({"id": 1, "method": "harness_start_admission",
        "params": {"idempotencyKey": "slot"}});
    let read = run(read, &|| ())["result"].clone();
    assert_eq!(
        (&read["state"], &read["turnStarted"]),
        (&json!("interrupted"), &json!(false)),
        "{read}"
    );
}

/// What a session commits stays in its changes, whoever commits it, across daemons, in the
/// project's folder as in a worktree.
#[test]
fn the_changes_of_a_session_keep_what_it_commits() {
    for placement in ["folder", "worktree"] {
        let steps = json!([{"command": "echo mine > mine.txt; echo two >> kept.txt"},
            {"text": "Done."}]);
        let trial = slow(json!({"steps": steps, "steps2": steps}));
        File::create(trial.0.join("go")).unwrap();
        // The user's, before the session.
        fs::write(trial.0.join("project/before.txt"), "before\n").unwrap();
        git(&trial, &["add", "."]);
        git(&trial, &["commit", "-qm", "Before"]);
        let base = git(&trial, &["rev-parse", "HEAD"]);
        let base = base.trim();
        let mut link = attach(&trial);
        let mut start = trial.first("Go");
        start["placement"] = json!(placement);
        link.call("harness_start", start);
        link.idle();
        let changes = |link: &mut Link| {
            let changes = link.call("harness_changes", json!({"taskId": "t"}));
            let files = changes["files"].as_array().unwrap().iter();
            let files: Vec<_> = files
                .map(|file| file["path"].as_str().unwrap().to_owned())
                .collect();
            let partial = changes["truncated"].as_bool().unwrap();
            (files, changes["base"].as_str().unwrap().to_owned(), partial)
        };
        let mut before = changes(&mut link);
        before.0.sort();
        let mine = |files: &[&str], base: &str| {
            let files = files
                .iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>();
            (files, base.to_owned(), false)
        };
        assert_eq!(before, mine(&["kept.txt", "mine.txt"], base), "{placement}");
        let folder = link.call("harness_session_folder", json!({"taskId": "t"}));
        let folder = folder.as_str().unwrap();
        git(&trial, &["-C", folder, "add", "."]);
        git(&trial, &["-C", folder, "commit", "-qm", "Mine"]);
        assert_eq!(
            changes(&mut link),
            mine(&["kept.txt", "mine.txt"], base),
            "{placement}"
        );
        link.call("server_shutdown", Value::Null);
        let mut link = attach(&trial);
        assert_eq!(
            changes(&mut link),
            mine(&["kept.txt", "mine.txt"], base),
            "{placement}"
        );
        // The next turns start from there too.
        link.call("harness_send", trial.message("Again"));
        link.idle();
        assert_eq!(changes(&mut link).1, base, "{placement}");
        link.call("server_shutdown", Value::Null);
        // A session older than this record: a worktree kept its commit, a folder nothing.
        let record = fs::read_dir(trial.data()).unwrap().flatten();
        let mut record = record.map(|entry| entry.path().join("session.json"));
        let record = record.find(|path| path.is_file()).unwrap();
        let mut kept: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        assert!(kept.as_object_mut().unwrap().remove("start").is_some());
        fs::write(&record, kept.to_string()).unwrap();
        let mut link = attach(&trial);
        let head = git(&trial, &["-C", folder, "rev-parse", "HEAD"]);
        let expected = match placement {
            "folder" => mine(&["kept.txt"], head.trim()),
            _ => mine(&["kept.txt", "mine.txt"], base),
        };
        assert_eq!(changes(&mut link), expected, "{placement}");
    }
}

/// A session opened in a folder of the repository: what `harness_changes` names is found by joining
/// `repo` and each path. In place, that folder and nothing around it; in a worktree, all of it, from
/// its root, where the session works.
#[test]
fn the_changes_of_a_session_in_a_subfolder_lead_to_its_files() {
    let write = json!([{"command": "echo mine >> kept.txt"}, {"text": "Done."}]);
    for placement in ["folder", "worktree"] {
        let trial = slow(json!({"steps": write, "steps2": write}));
        File::create(trial.0.join("go")).unwrap();
        let project = trial.0.join("project");
        fs::create_dir(project.join("sub")).unwrap();
        fs::write(project.join("sub/kept.txt"), "one\n").unwrap();
        git(&trial, &["add", "."]);
        git(&trial, &["commit", "-qm", "A folder"]);
        let mut link = attach(&trial);
        let mut start = trial.first("Go");
        start["repo"] = json!(project.join("sub"));
        start["placement"] = json!(placement);
        link.call("harness_start", start);
        link.idle();
        let folder = link.call("harness_session_folder", json!({"taskId": "t"}));
        let folder = Path::new(folder.as_str().unwrap()).to_owned();
        // The user's, around the session's.
        fs::write(project.join("kept.txt"), "one\nuser\n").unwrap();
        let changes = link.call("harness_changes", json!({"taskId": "t"}));
        let told = changes["files"].as_array().unwrap();
        assert_eq!(changes["repo"], json!(folder), "{placement}");
        assert_eq!(told.len(), 1, "{placement}: {changes}");
        let file = folder.join(told[0]["path"].as_str().unwrap());
        assert_eq!(fs::read_to_string(file).unwrap(), "one\nmine\n");
        let own = folder == project.join("sub").canonicalize().unwrap();
        assert_eq!(own, placement == "folder", "{}", folder.display());
    }
}
