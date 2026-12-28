//! Starts under a key (`harness_start` with `idempotencyKey`, `harness_start_admission`), on the
//! real daemon, killed (SIGKILL) at the moments that matter: with the states, the refusals and the
//! guarantees of `docs/agents/start-admissions.md`, which are the Kernel's.

mod machine;

use machine::{Link, Trial, program, until};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};

const KEPT: &str = "start-admissions.json";

fn keyed(trial: &Trial, key: &str) -> Value {
    let mut start = trial.first("Go");
    start["idempotencyKey"] = json!(key);
    start
}

/// What `harness_start_admission` says of `key`: its state, and whether its turn started.
fn state(link: &mut Link, key: &str) -> (String, bool) {
    let read = link.call("harness_start_admission", json!({"idempotencyKey": key}));
    assert_eq!(
        (&read["admitted"], &read["taskId"]),
        (&json!(true), &json!("t")),
        "{read}"
    );
    assert!(read["admittedAtMs"].as_i64().unwrap() >= read["knownSinceMs"].as_i64().unwrap());
    let state = read["state"].as_str().unwrap().to_owned();
    (state, read["turnStarted"].as_bool().unwrap())
}

fn is(state: &str, started: bool) -> (String, bool) {
    (state.to_owned(), started)
}

/// The messages that the engine received.
fn prompts(trial: &Trial) -> usize {
    let log = fs::read_to_string(trial.0.join("log.jsonl")).unwrap_or_default();
    log.lines()
        .filter(|line| line.starts_with("{\"prompt\""))
        .count()
}

/// The machine stops: nothing of the daemon runs on.
fn kill(trial: &Trial) {
    let daemons = trial.daemons();
    assert_eq!(daemons.len(), 1);
    let mut kill = Command::new("kill");
    assert!(
        kill.args(["-9", &daemons[0].to_string()])
            .status()
            .unwrap()
            .success()
    );
    until("the daemon is still there", || trial.daemons().is_empty());
}

fn logged(trial: &Trial, what: &str) {
    let log = trial.0.join("log.jsonl");
    until(what, || {
        fs::read_to_string(&log).is_ok_and(|log| log.contains(what))
    });
}

fn repository(trial: &Trial) {
    for args in [
        &["init", "-q"][..],
        &["commit", "-q", "--allow-empty", "-m", "Initial"],
    ] {
        let git = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .current_dir(trial.0.join("project"))
            .status();
        assert!(git.unwrap().success());
    }
}

const INTERRUPTED: &str = "this start was admitted, then stopped before its first turn";
const USED: &str = "the idempotency key was already used for another request";

#[test]
fn a_start_sent_again_under_its_key_gets_its_first_answer_and_starts_nothing() {
    let trial = Trial::new(json!({"steps": [
        {"command": "touch began; until test -f go; do sleep 0.05; done"}, {"text": "Done."}]}));
    let mut link = trial.attach();
    assert_eq!(
        link.call("harness_status", Value::Null)["startAdmissionProtocol"],
        1
    );
    let never = link.call(
        "harness_start_admission",
        json!({"idempotencyKey": "slot-1"}),
    );
    let since = never["knownSinceMs"].as_i64().unwrap();
    assert_eq!(never, json!({"admitted": false, "knownSinceMs": since}));
    let mut start = keyed(&trial, "slot-1");
    let first = link.call("harness_start", start.clone());
    until("the command did not start", || trial.made("began"));
    assert_eq!(state(&mut link, "slot-1"), is("started", true));
    // While it runs, from another client, and in another order of its fields.
    let mut other = trial.attach();
    let line = format!(
        "{{\"id\":77,\"method\":\"harness_start\",\"params\":{{{}}}}}",
        [
            "idempotencyKey",
            "consigne",
            "placement",
            "engine",
            "repo",
            "permissionMode",
            "taskId"
        ]
        .map(|key| format!("\"{key}\":{}", start[key]))
        .join(",")
    );
    writeln!(other.input.as_mut().unwrap(), "{line}").unwrap();
    assert_eq!(other.line()["result"], first);
    // Not the same request: a field left out is not a field set to null.
    let mut changed = start.clone();
    changed["model"] = Value::Null;
    assert!(link.refused("harness_start", changed).contains(USED));
    // Another key for a session that exists is refused as any start is, and stays free.
    let error = link.refused("harness_start", keyed(&trial, "slot-2"));
    assert!(error.contains("already exists"), "{error}");
    let read = link.call(
        "harness_start_admission",
        json!({"idempotencyKey": "slot-2"}),
    );
    assert_eq!(read["admitted"], false);
    File::create(trial.0.join("project/go")).unwrap();
    link.idle();
    // Whatever became of the project and of the daemon since.
    link.call("server_shutdown", Value::Null);
    fs::rename(trial.0.join("project"), trial.0.join("moved")).unwrap();
    let mut link = trial.attach();
    assert_eq!(link.call("harness_start", start.clone()), first);
    assert_eq!(state(&mut link, "slot-1"), is("started", true));
    let read = link.call(
        "harness_start_admission",
        json!({"idempotencyKey": "slot-1"}),
    );
    assert_eq!(read["knownSinceMs"], since);
    assert_eq!((prompts(&trial), link.turns()), (1, 1));
    // The key and the message are not kept there.
    let kept = fs::read_to_string(trial.data().join(KEPT)).unwrap();
    assert!(!kept.contains("slot-1") && !kept.contains("Go"), "{kept}");
    assert_eq!(machine::mode(&trial.data().join(KEPT)), 0o600);
    start["idempotencyKey"] = json!("");
    assert!(
        link.refused("harness_start", start.clone())
            .contains("1 to 256 bytes")
    );
    start["idempotencyKey"] = json!("slot-3");
    start["ephemeral"] = json!(true);
    assert!(
        link.refused("harness_start", start)
            .contains("an ephemeral session keeps no journal")
    );
    let error = link.refused("harness_start_admission", json!({}));
    assert!(error.contains("missing field: idempotencyKey"), "{error}");
}

#[test]
fn clients_that_start_under_one_key_together_start_one_session() {
    let trial = Trial::new(json!({"steps": [{"text": "Done."}]}));
    let mut links: Vec<Link> = (0..6).map(|_| trial.attach()).collect();
    for link in &mut links {
        link.call("server_version", Value::Null);
    }
    for link in &mut links {
        link.ask("harness_start", keyed(&trial, "same"));
    }
    for link in &mut links {
        let answer = link.line();
        assert_eq!(
            answer["result"],
            json!({"taskId": "t","conversationHistoryRevision":0}),
            "{answer}"
        );
    }
    links[0].idle();
    assert_eq!((prompts(&trial), links[0].turns()), (1, 1));
}

/// Killed between the admission and the session: the admission is on the disk, nothing else is
/// done, then or later.
#[test]
fn a_daemon_killed_while_it_makes_the_session_leaves_an_interrupted_start() {
    let trial = Trial::new(json!({"steps": [{"text": "Done."}]}));
    repository(&trial);
    let real = Command::new("which").arg("git").output().unwrap().stdout;
    let bin = trial.0.join("bin");
    fs::create_dir(&bin).unwrap();
    program(
        &bin.join("git"),
        // The worktree is made, and Git does not come back.
        &format!(
            "#!/bin/sh\ncase \"$*\" in *'worktree add'*) {git} \"$@\"; touch '{root}/placing'\n\
             while [ -d '{root}' ]; do sleep 0.1; done; exit 1;; esac\nexec {git} \"$@\"\n",
            git = String::from_utf8(real).unwrap().trim(),
            root = trial.0.display()
        ),
    );
    let inherited = std::env::var_os("PATH").unwrap();
    let path = std::iter::once(bin).chain(std::env::split_paths(&inherited));
    let path = std::env::join_paths(path).unwrap();
    let mut link = trial.attach_with(|command| {
        command.env("PATH", path);
    });
    let mut start = keyed(&trial, "slot");
    start["placement"] = json!("worktree");
    link.ask("harness_start", start.clone());
    until("no worktree was asked for", || {
        trial.0.join("placing").exists()
    });
    let kept = fs::read_to_string(trial.data().join(KEPT)).unwrap();
    assert!(
        kept.contains("\"taskId\":\"t\""),
        "admitted after the worktree: {kept}"
    );
    assert!(trial.0.join("project.worktrees").exists());
    kill(&trial);
    let mut link = trial.attach();
    assert_eq!(state(&mut link, "slot"), is("interrupted", false));
    assert!(
        link.refused("harness_start", start)
            .starts_with(INTERRUPTED)
    );
    assert_eq!(link.call("subscribe", Value::Null)["tasks"], json!([]));
    assert_eq!(prompts(&trial), 0);
    // Nothing of the session stays, in the data nor beside the project.
    assert!(!trial.0.join("project.worktrees").exists());
    let folders = fs::read_dir(trial.data()).unwrap().flatten();
    assert_eq!(folders.filter(|entry| entry.path().is_dir()).count(), 0);
    // A new key starts, and the old one still says what it was.
    link.call("harness_start", keyed(&trial, "slot-again"));
    link.idle();
    assert_eq!(state(&mut link, "slot-again"), is("started", true));
    assert_eq!(state(&mut link, "slot"), is("interrupted", false));
}

/// Killed while the engine starts: the session is there, its message went nowhere.
#[test]
fn a_daemon_killed_before_the_first_message_leaves_an_interrupted_start() {
    let trial = Trial::new(json!({"hang_init": true, "steps": [{"text": "never"}]}));
    let mut link = trial.attach();
    let start = keyed(&trial, "slot");
    link.call("harness_start", start.clone());
    assert_eq!(state(&mut link, "slot"), is("starting", false));
    logged(&trial, "initialize");
    assert_eq!(state(&mut link, "slot"), is("starting", false));
    kill(&trial);
    fs::write(
        trial.0.join("script.json"),
        json!({"steps": [{"text": "Later."}], "steps2": [{"text": "Later."}]}).to_string(),
    )
    .unwrap();
    for _ in 0..2 {
        let mut link = trial.attach();
        assert_eq!(state(&mut link, "slot"), is("interrupted", false));
        assert!(
            link.refused("harness_start", start.clone())
                .starts_with(INTERRUPTED)
        );
        let thread = link.thread().join("\n");
        assert!(thread.contains("Bash turn interrupted."), "{thread}");
        assert_eq!((prompts(&trial), link.turns()), (0, 1));
        link.call("server_shutdown", Value::Null);
    }
    // The user goes on with the session: that turn is not the one it was started with.
    let mut link = trial.attach();
    link.call("harness_send", trial.message("Now"));
    link.idle();
    assert_eq!(prompts(&trial), 1);
    assert_eq!(state(&mut link, "slot"), is("interrupted", false));
}

#[test]
fn a_daemon_killed_during_the_first_turn_leaves_a_started_one_that_never_runs_again() {
    let trial = Trial::new(json!({"steps": [
        {"command": "echo run >> runs; touch began; sleep 60"}, {"text": "never"}]}));
    let mut link = trial.attach();
    let start = keyed(&trial, "slot");
    let first = link.call("harness_start", start.clone());
    until("the command did not start", || trial.made("began"));
    kill(&trial);
    let mut link = trial.attach();
    assert_eq!(state(&mut link, "slot"), is("started", true));
    assert_eq!(link.call("harness_start", start), first);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!((prompts(&trial), link.turns()), (1, 1));
    assert_eq!(
        fs::read_to_string(trial.0.join("project/runs")).unwrap(),
        "run\n"
    );
}

/// Its engine is not there: the message went nowhere, and will not under this key.
#[test]
fn a_first_turn_whose_engine_cannot_start_is_failed_for_good() {
    let trial = Trial::new(json!({"steps": [{"text": "Now."}], "steps2": [{"text": "Now."}]}));
    let claude = trial.0.join("claude");
    fs::rename(&claude, trial.0.join("away")).unwrap();
    let mut link = trial.attach();
    let start = keyed(&trial, "slot");
    let first = link.call("harness_start", start.clone());
    link.idle();
    assert_eq!(state(&mut link, "slot"), is("failed", false));
    fs::rename(trial.0.join("away"), &claude).unwrap();
    assert_eq!(link.call("harness_start", start.clone()), first);
    link.call("server_shutdown", Value::Null);
    let mut link = trial.attach();
    assert_eq!(state(&mut link, "slot"), is("failed", false));
    link.call("harness_send", trial.message("Again"));
    link.idle();
    assert_eq!(prompts(&trial), 1);
    assert_eq!(state(&mut link, "slot"), is("failed", false));
}

/// What a check refuses leaves the key free and nothing behind, with a key or without.
#[test]
fn a_refused_start_leaves_its_key_free_and_nothing_of_its_session() {
    let trial = Trial::new(json!({"steps": [{"text": "Done."}]}));
    let mut link = trial.attach();
    link.call("server_version", Value::Null);
    let folders = |path: PathBuf| {
        let entries = fs::read_dir(path).into_iter().flatten().flatten();
        entries.filter(|entry| entry.path().is_dir()).count()
    };
    for key in [json!("slot"), Value::Null] {
        let mut start = trial.first("Go");
        start["idempotencyKey"] = key.clone();
        start["placement"] = json!("worktree");
        let error = link.refused("harness_start", start.clone());
        assert!(error.contains("needs a Git repository"), "{error}");
        start["placement"] = json!("folder");
        start["account"] = json!("gone");
        start["accountHome"] = json!(trial.0.join("no-such-account"));
        let error = link.refused("harness_start", start);
        assert!(
            error.contains("account of this Bash session is gone"),
            "{error}"
        );
        assert_eq!(link.call("subscribe", Value::Null)["tasks"], json!([]));
        assert_eq!(folders(trial.data()), 0);
    }
    let read = link.call("harness_start_admission", json!({"idempotencyKey": "slot"}));
    assert_eq!(read["admitted"], false);
    // The same key and the same task, once the cause is gone.
    repository(&trial);
    let mut start = keyed(&trial, "slot");
    start["placement"] = json!("worktree");
    link.call("harness_start", start);
    link.idle();
    assert_eq!(state(&mut link, "slot"), is("started", true));
}

#[test]
fn the_key_of_a_deleted_session_stays_known_and_starts_nothing() {
    let trial = Trial::new(json!({"steps": [{"text": "Done."}]}));
    let mut link = trial.attach();
    let start = keyed(&trial, "slot");
    link.call("harness_start", start.clone());
    link.idle();
    assert!(
        link.call("harness_delete", json!({"taskId": "t"}))
            .is_null()
    );
    for _ in 0..2 {
        assert_eq!(state(&mut link, "slot"), is("deleted", true));
        let error = link.refused("harness_start", start.clone());
        assert!(
            error.starts_with("the session started under this idempotency key was deleted since"),
            "{error}"
        );
        link.call("server_shutdown", Value::Null);
        link = trial.attach();
    }
    // The task may be used again, by another key: each says its own.
    link.call("harness_start", keyed(&trial, "slot-2"));
    link.idle();
    assert_eq!(state(&mut link, "slot-2"), is("started", true));
    assert_eq!(state(&mut link, "slot"), is("deleted", true));
    assert_eq!(prompts(&trial), 2);
}

/// The one client of a daemon on its standard streams quits while the engine starts.
#[test]
fn a_client_that_quits_before_the_first_message_leaves_an_interrupted_start() {
    let trial = Trial::new(json!({"hang_init": true, "steps": [{"text": "never"}]}));
    let data = trial.data();
    let run = |requests: &[Value]| -> Vec<Value> {
        let mut daemon = trial
            .command(&["--data", data.to_str().unwrap(), "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = daemon.stdin.take().unwrap();
        for request in requests {
            writeln!(input, "{request}").unwrap();
        }
        let mut lines = BufReader::new(daemon.stdout.take().unwrap()).lines();
        let mut answers = Vec::new();
        while answers.len() < requests.len() {
            let line: Value = serde_json::from_str(&lines.next().unwrap().unwrap()).unwrap();
            if !line["id"].is_null() {
                answers.push(line);
            }
        }
        if requests[0]["method"] == "harness_start" {
            logged(&trial, "initialize");
        }
        drop(input);
        assert!(daemon.wait().unwrap().success());
        answers
    };
    run(&[json!({"id": 1, "method": "harness_start", "params": keyed(&trial, "slot")})]);
    let read = json!({"id": 1, "method": "harness_start_admission",
        "params": {"idempotencyKey": "slot"}});
    let read = &run(&[read])[0]["result"];
    assert_eq!(
        (&read["state"], &read["turnStarted"]),
        (&json!("interrupted"), &json!(false)),
        "{read}"
    );
    assert_eq!(prompts(&trial), 0);
}
