//! `orcharness-bash attach --data <dir>`, as a client runs it through `ssh`: one daemon, started
//! once and out of the client's session, private, that goes on without its client; a slow link
//! that is not cut; a message sent twice under one key; and the update of a daemon that runs.

mod machine;

use machine::{LOG, Link, SOCKET, Trial, mode, output, program, until};
use serde_json::{Value, json};
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

#[test]
fn a_program_just_copied_says_what_it_is_and_writes_nothing() {
    let trial = Trial::new(json!({}));
    let (home, absent) = (trial.0.join("home"), trial.0.join("absent"));
    for (flag, said) in [
        (
            "--version",
            concat!("orcharness-bash ", env!("CARGO_PKG_VERSION")),
        ),
        ("--harness-id", "orcharness-bash"),
        (
            "--rpc-protocol",
            &orcharness_rpc::PROTOCOL_VERSION.to_string(),
        ),
    ] {
        for data in [&[][..], &["--data", absent.to_str().unwrap()]] {
            let out = output(trial.command(&[flag]).args(data).env_remove("SHELL"));
            assert!(out.status.success(), "{flag}");
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), said);
        }
    }
    assert!(!absent.exists());
    assert_eq!(fs::read_dir(home).unwrap().count(), 0);
}

/// The folder a running process works in.
fn working_folder(pid: u32) -> PathBuf {
    if cfg!(target_os = "linux") {
        return std::fs::read_link(format!("/proc/{pid}/cwd")).unwrap();
    }
    let listed = Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-Fn", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let listed = String::from_utf8(listed.stdout).unwrap();
    let folder = listed.lines().find_map(|line| line.strip_prefix('n'));
    folder.expect("no working folder").into()
}

#[test]
fn clients_that_come_together_share_one_private_daemon_that_outlives_them() {
    let trial = Trial::new(json!({}));
    let mut links: Vec<Link> = (0..5).map(|_| trial.attach()).collect();
    for link in &mut links {
        let status = link.call("harness_status", Value::Null);
        assert_eq!(status["dataDir"], json!(trial.data()));
        assert_eq!(status["available"], true, "{status}");
        let version = link.call("server_version", Value::Null);
        assert_eq!(version, status["version"]);
        // Present in a package only: this one is not.
        assert_eq!(
            status["buildId"].as_str(),
            option_env!("ORCHARNESS_KERNEL_BUILD_ID")
        );
    }
    until("more than one daemon", || trial.daemons().len() == 1);
    let daemon = trial.daemons()[0];
    let data = trial.data();
    assert_eq!(mode(&data), 0o700);
    // Its parent too, made with it.
    assert_eq!(mode(data.parent().unwrap()), 0o700);
    assert_eq!(mode(&data.join(SOCKET)), 0o600);
    assert_eq!(mode(&data.join(LOG)), 0o600);
    // A session of its own: a signal to the client's group or terminal does not reach it.
    let group = Command::new("ps")
        .args(["-o", "pgid=", "-p", &daemon.to_string()])
        .output();
    let group = String::from_utf8(group.unwrap().stdout).unwrap();
    assert_eq!(group.trim(), daemon.to_string());
    // Nor does it work in the client's folder, which may be deleted while it serves others.
    assert_eq!(working_folder(daemon), Path::new("/"));
    let last = links.pop().unwrap();
    links.into_iter().for_each(Link::close);
    last.cut();
    let mut next = trial.attach();
    assert!(next.call("server_version", Value::Null).is_string());
    assert_eq!(trial.daemons(), [daemon]);
}

#[test]
fn a_turn_goes_on_without_its_client_and_the_next_one_reads_it_all() {
    let trial = Trial::new(json!({
        "steps": [
            {"command": "touch began; until test -f go; do sleep 0.05; done; echo said-meanwhile"},
            {"text": "Done without you."}
        ],
        "steps2": [
            {"command": "touch again; until test -f go2; do sleep 0.05; done; echo second-one"},
            {"text": "Done again."}
        ]
    }));
    let mut link = trial.attach();
    link.call("harness_start", trial.first("go"));
    until("the command did not start", || trial.made("began"));
    link.cut();
    let mut link = trial.attach();
    assert_eq!(link.state(), "running");
    File::create(trial.0.join("project/go")).unwrap();
    link.idle();
    let thread = link.thread().join("\n");
    assert!(
        thread.contains("said-meanwhile") && thread.contains("Done without you."),
        "{thread}"
    );
    // The same when the client leaves of itself, its last request read.
    link.call("harness_send", trial.message("go on"));
    until("the command did not start", || trial.made("again"));
    link.close();
    File::create(trial.0.join("project/go2")).unwrap();
    let mut link = trial.attach();
    link.idle();
    let thread = link.thread().join("\n");
    assert!(
        thread.contains("second-one") && thread.contains("Done again."),
        "{thread}"
    );
    assert!(!thread.contains("interrupted"), "{thread}");
    assert_eq!(link.turns(), 2);
}

#[test]
fn a_client_that_has_said_all_still_gets_its_answers() {
    let trial = Trial::new(json!({}));
    let mut link = trial.attach();
    link.ask("harness_status", Value::Null);
    link.ask("server_version", Value::Null);
    drop(link.input.take());
    assert_eq!(link.line()["id"], 1);
    assert_eq!(link.line()["id"], 2);
    link.close();
}

/// A saved session whose thread is one answer of `size` bytes and more.
fn long_thread(trial: &Trial, size: usize) {
    let runs = trial.data().join("long");
    fs::create_dir_all(&runs).unwrap();
    File::create(trial.data().join("orcharness-bash.data")).unwrap();
    let entry = |n: usize| {
        json!({"role": "assistant", "turn": 1,
            "content": [{"type": "text", "text": format!("{n} {}", "x".repeat(16 * 1024))}]})
    };
    let entries: Vec<_> = (0..size / (16 * 1024)).map(entry).collect();
    let session = json!({"taskId": "t", "folder": trial.0.join("project"), "created": 1,
        "turns": 1, "engine": "claude-bash", "entries": entries});
    fs::write(runs.join("session.json"), session.to_string()).unwrap();
}

#[test]
fn a_slow_link_is_not_cut_where_a_client_that_does_not_read_is() {
    let trial = Trial::new(json!({}));
    long_thread(&trial, 12 * 1024 * 1024);
    let slow = Duration::from_millis(2500);
    let mut link = trial.attach();
    link.ask("harness_transcript", json!({"taskId": "t"}));
    // Five times what the daemon gives a client that does not read.
    std::thread::sleep(slow);
    let thread = link.line();
    let entries = thread["result"].as_array().unwrap();
    assert_eq!(entries.len(), 12 * 64);
    assert!(entries.last().unwrap().to_string().contains("767 xxx"));
    assert!(link.call("server_version", Value::Null).is_string());
    // The daemon kept its own delay, on its socket.
    let mut direct = UnixStream::connect(trial.data().join(SOCKET)).unwrap();
    let asked = json!({"id": 1, "method": "harness_transcript", "params": {"taskId": "t"}});
    writeln!(direct, "{asked}").unwrap();
    std::thread::sleep(slow);
    let mut said = Vec::new();
    let _ = direct.read_to_end(&mut said);
    assert!(said.len() < 12 * 1024 * 1024, "{}", said.len());
}

#[test]
fn a_message_sent_twice_under_one_key_runs_once_even_past_a_restart() {
    let trial = Trial::new(json!({
        "steps": [{"text": "First."}],
        "steps2": [
            {"command": "echo run >> runs; touch began; until test -f go; do sleep 0.05; done"},
            {"text": "Second."}
        ]
    }));
    let mut link = trial.attach();
    let status = link.call("harness_status", Value::Null);
    assert_eq!(status["idempotencyProtocol"], 1);
    link.call("harness_start", trial.first("go"));
    link.idle();
    let mut sent = trial.message("again");
    sent["idempotencyKey"] = json!("client-key-1");
    // A refused message leaves its key free: the same one may be sent again.
    let mut refused = sent.clone();
    refused["account"] = json!("gone");
    refused["accountHome"] = json!(trial.0.join("no-such-account"));
    let error = link.refused("harness_send", refused);
    assert!(error.contains("account"), "{error}");
    let first = link.call("harness_send", sent.clone());
    until("the command did not start", || trial.made("began"));
    // The link was cut before the answer: the client asks again, on another one, while the turn
    // runs. Without the key, that is an error.
    link.cut();
    let mut link = trial.attach();
    assert_eq!(link.call("harness_send", sent.clone()), first);
    let error = link.refused("harness_send", trial.message("again"));
    assert!(error.contains("already running"), "{error}");
    let mut other = sent.clone();
    other["consigne"] = json!("something else");
    let error = link.refused("harness_send", other.clone());
    assert!(
        error.contains("already used for another request"),
        "{error}"
    );
    let error = link.refused("harness_resume", sent.clone());
    assert!(
        error.contains("already used for another request"),
        "{error}"
    );
    other["idempotencyKey"] = json!("k".repeat(257));
    let error = link.refused("harness_send", other);
    assert!(error.contains("1 to 256 bytes"), "{error}");
    // The daemon dies in the middle of the turn, then another one takes its place.
    let daemon = trial.daemons();
    assert_eq!(daemon.len(), 1);
    let kill = Command::new("kill")
        .args(["-9", &daemon[0].to_string()])
        .status();
    assert!(kill.unwrap().success());
    let mut link = trial.attach();
    assert_ne!(trial.daemons(), daemon);
    assert_eq!(link.call("harness_send", sent.clone()), first);
    assert_eq!(link.state(), "closed");
    let thread = link.thread().join("\n");
    assert_eq!(thread.matches("again").count(), 1, "{thread}");
    assert!(thread.contains("Bash turn interrupted."), "{thread}");
    assert_eq!(link.turns(), 2);
    let runs = fs::read_to_string(trial.0.join("project/runs")).unwrap();
    assert_eq!(runs, "run\n");
    // The next message is another one.
    File::create(trial.0.join("project/go")).unwrap();
    sent["idempotencyKey"] = json!("client-key-2");
    link.call("harness_send", sent);
    link.idle();
    assert_eq!(link.turns(), 3);
}

#[test]
fn a_message_bound_to_a_turn_runs_only_after_that_turn_and_its_key_tells_so() {
    let trial = Trial::new(json!({
        "steps": [{"text": "First."}], "steps2": [{"text": "Second."}],
        "steps3": [{"text": "Third."}], "steps4": [{"text": "Fourth."}]
    }));
    let mut link = trial.attach();
    let status = link.call("harness_status", Value::Null);
    assert_eq!(status["sendAdmissionProtocol"], 1);
    link.call("harness_start", trial.first("one"));
    link.idle();
    let bound = |text: &str, turn: u64, key: &str| {
        let mut message = trial.message(text);
        message["expectedTurn"] = json!(turn);
        message["idempotencyKey"] = json!(key);
        message
    };
    let told = |link: &mut Link, key: &str| {
        let params = json!({"taskId": "t", "idempotencyKey": key});
        link.call("harness_send_admission", params)
    };
    let changed = orcharness_rpc::admission::EXPECTED_TURN_CHANGED;
    // Behind and ahead of the thread: nothing is taken, and the key stays free.
    for turn in [0, 2] {
        let error = link.refused("harness_send", bound("late", turn, "bound"));
        assert_eq!(error, changed);
    }
    assert_eq!(told(&mut link, "bound"), json!({"admitted": false}));
    link.call("harness_send", bound("two", 1, "bound"));
    link.idle();
    let taken = json!({"admitted": true, "state": "started", "turn": 2});
    assert_eq!(told(&mut link, "bound"), taken);
    // Sent again, though the thread went on: the same message, already taken.
    link.call("harness_send", bound("two", 1, "bound"));
    assert_eq!(link.turns(), 2);
    // The turn the client saw was taken back since: the last one is the turn before.
    let undone = link.call(
        "harness_undo_conversation_turn",
        json!({"taskId": "t", "expectedTurn": 2, "expectedRevision": 0, "files": "keep",
            "idempotencyKey": "undo"}),
    );
    assert_eq!(undone["status"], "done", "{undone}");
    let revised = |mut message: Value| {
        message["expectedConversationRevision"] = json!(1);
        message
    };
    let error = link.refused("harness_send", revised(bound("late", 2, "third")));
    assert_eq!(error, changed);
    // The next daemon knows the key too, and opens the session under the same rule.
    let daemon = trial.daemons();
    let kill = Command::new("kill")
        .args(["-9", &daemon[0].to_string()])
        .status();
    assert!(kill.unwrap().success());
    let mut link = trial.attach();
    assert_eq!(told(&mut link, "bound"), taken);
    let error = link.refused("harness_resume", revised(bound("late", 2, "third")));
    assert_eq!(error, changed);
    link.call("harness_resume", revised(bound("three", 1, "third")));
    link.idle();
    assert_eq!(told(&mut link, "third")["state"], "started");
    let thread = link.thread().join("\n");
    assert!(!thread.contains("late"), "{thread}");
    // A session this daemon does not know is no proof that nothing was sent.
    let unknown = json!({"taskId": "gone", "idempotencyKey": "bound"});
    link.refused("harness_send_admission", unknown);
    let mut keyless = bound("late", 3, "none");
    keyless.as_object_mut().unwrap().remove("idempotencyKey");
    let error = link.refused("harness_send", keyless);
    assert!(error.contains("needs an idempotencyKey"), "{error}");
}

/// What a second client can know about the turn it is showing.
fn stop_guard(link: &mut Link, turn: u32) -> Value {
    let journal = link.call("harness_journal", json!({"taskId": "t"}));
    let entries = journal.as_array().unwrap();
    let created = entries
        .iter()
        .find(|e| e["kind"] == "task.created")
        .unwrap();
    let started = entries
        .iter()
        .find(|e| e["kind"] == "turn.started" && e["turn"] == turn)
        .unwrap();
    json!({
        "taskId": "t", "expectedCreated": created["seq"], "expectedCreatedMs": created["tsMs"],
        "expectedTurn": turn, "expectedStartedSeq": started["seq"]
    })
}

#[test]
fn guarded_stop_from_a_second_client_does_not_interrupt_the_next_turn() {
    let trial = Trial::new(json!({
        "steps": [
            {"command": "touch first; until test -f go; do sleep 0.05; done"},
            {"text": "First done."}
        ],
        "steps2": [
            {"command": "touch second; until test -f go2; do sleep 0.05; done"},
            {"text": "Second done."}
        ]
    }));
    let (mut owner, mut observer) = (trial.attach(), trial.attach());
    owner.call("harness_start", trial.first("one"));
    until("first turn did not start", || trial.made("first"));
    let delayed = stop_guard(&mut observer, 1);
    File::create(trial.0.join("project/go")).unwrap();
    owner.idle();
    owner.call("harness_send", trial.message("two"));
    until("second turn did not start", || trial.made("second"));
    let current = stop_guard(&mut owner, 2);
    let stopped = observer.call("harness_stop_turn", delayed);
    assert_eq!(stopped, false, "{:?}", owner.thread());
    assert_eq!(owner.state(), "running");
    File::create(trial.0.join("project/go2")).unwrap();
    owner.idle();
    assert_eq!(observer.call("harness_stop_turn", current), false);
    let thread = owner.thread().join("\n");
    assert!(thread.contains("Second done."), "{thread}");
    assert!(!thread.contains("interrupted"), "{thread}");
    assert_eq!(owner.turns(), 2);
}

#[test]
fn guarded_stop_requires_the_current_creation_and_every_turn_identifier() {
    let trial = Trial::new(json!({"steps": [
        {"command": "touch active; until test -f go; do sleep 0.05; done"},
        {"text": "Replacement finished."}
    ]}));
    let (mut owner, mut observer) = (trial.attach(), trial.attach());
    let method = "harness_stop_turn";
    let status = observer.call("harness_status", Value::Null);
    assert_eq!(status["stopTurnProtocol"], 1);
    assert_eq!(status["stopProtocol"], 1);
    owner.call("harness_start", trial.first("stop me"));
    until("turn did not start", || trial.made("active"));
    let guard = stop_guard(&mut observer, 1);
    for field in [
        "expectedCreated",
        "expectedCreatedMs",
        "expectedTurn",
        "expectedStartedSeq",
    ] {
        let mut stale = guard.clone();
        stale[field] = json!(guard[field].as_u64().unwrap() + 1);
        assert_eq!(observer.call(method, stale), false, "{field}");
        let mut invalid = guard.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(!observer.refused(method, invalid.clone()).is_empty());
        for value in [json!(-1), json!(0), json!("1")] {
            invalid[field] = value;
            assert!(!observer.refused(method, invalid.clone()).is_empty());
        }
    }
    let mut invalid = guard.clone();
    invalid["turn"] = json!(1);
    assert!(!observer.refused(method, invalid).is_empty());
    for id in ["", " ", &"x".repeat(129)] {
        let mut invalid = guard.clone();
        invalid["taskId"] = json!(id);
        assert!(!observer.refused(method, invalid).is_empty());
    }
    assert_eq!(owner.state(), "running");
    assert_eq!(observer.call(method, guard.clone()), true);
    assert_eq!(owner.state(), "idle");
    assert_eq!(observer.call(method, guard.clone()), false);
    let transcript = owner.call("harness_transcript", json!({"taskId": "t"}));
    assert_eq!(
        transcript.as_array().unwrap().last().unwrap()["content"][0]["kind"],
        "turn.interrupted"
    );
    owner.call("harness_delete", json!({"taskId": "t"}));
    assert_eq!(observer.call(method, guard.clone()), false);
    fs::remove_file(trial.0.join("project/active")).unwrap();
    owner.call("harness_start", trial.first("replacement"));
    until("replacement did not start", || trial.made("active"));
    let replacement = stop_guard(&mut owner, 1);
    assert_ne!(guard["expectedCreated"], replacement["expectedCreated"]);
    assert_eq!(observer.call(method, guard), false);
    assert_eq!(owner.state(), "running");
    File::create(trial.0.join("project/go")).unwrap();
    owner.idle();
    assert!(owner.thread().join("\n").contains("Replacement finished."));
}

#[test]
fn two_clients_that_send_the_same_key_together_start_one_turn() {
    let trial = Trial::new(json!({"steps": [{"text": "First."}], "steps2": [{"text": "Second."}]}));
    let mut link = trial.attach();
    link.call("harness_start", trial.first("go"));
    link.idle();
    let mut sent = trial.message("again");
    sent["idempotencyKey"] = json!("same");
    let mut links: Vec<Link> = (0..6).map(|_| trial.attach()).collect();
    for link in &mut links {
        link.call("server_version", Value::Null);
    }
    links
        .iter_mut()
        .for_each(|link| link.ask("harness_send", sent.clone()));
    for link in &mut links {
        let answer = link.line();
        assert_eq!(
            answer["result"],
            json!({"taskId": "t","conversationHistoryRevision":0}),
            "{answer}"
        );
    }
    link.idle();
    assert_eq!(link.turns(), 2);
}

#[test]
fn an_older_daemon_ends_for_its_update_when_it_does_not_work() {
    let trial = Trial::new(json!({
        "steps": [
            {"command": "touch began; until test -f go; do sleep 0.05; done"},
            {"text": "Finished first."}
        ]
    }));
    let mut link = trial.attach();
    link.call("harness_start", trial.first("go"));
    until("the command did not start", || trial.made("began"));
    let older = trial.daemons();
    // What the client compares with the program it installed.
    let version = link.call("server_version", Value::Null);
    let installed = output(&mut trial.command(&["--version"])).stdout;
    assert_eq!(json!(String::from_utf8(installed).unwrap().trim()), version);
    let busy = link.refused("server_shutdown_for_update", Value::Null);
    assert!(busy.contains("running turn"), "{busy}");
    // Refused, it goes on as before, and so does its turn.
    assert_eq!(link.state(), "running");
    File::create(trial.0.join("project/go")).unwrap();
    link.idle();
    let mut daemon = older.clone();
    // The next client comes as the older daemon ends: never on the one that leaves.
    for _ in 0..8 {
        assert_eq!(
            link.call("server_shutdown_for_update", Value::Null),
            Value::Null
        );
        link = trial.attach();
        assert!(link.thread().join("\n").contains("Finished first."));
        let next = trial.daemons();
        assert!(next.len() <= 2 && next != daemon, "{daemon:?} {next:?}");
        daemon = next;
    }
    until("an older daemon is still there", || {
        trial.daemons().len() == 1
    });
    assert_ne!(trial.daemons(), older);
}

#[test]
fn a_folder_that_cannot_be_served_is_refused_with_the_reason() {
    let trial = Trial::new(json!({}));
    let refused = |command: &mut Command| {
        let out = output(command);
        assert!(!out.status.success());
        assert!(out.stdout.is_empty());
        String::from_utf8(out.stderr).unwrap()
    };
    let attach =
        |data: &Path| refused(&mut trial.command(&["attach", "--data", data.to_str().unwrap()]));
    let said = refused(&mut trial.command(&["attach"]));
    assert!(said.contains("attach --data"), "{said}");
    // Not Bash's: nothing is started, and nothing written there.
    let taken = trial.0.join("taken");
    fs::create_dir(&taken).unwrap();
    fs::set_permissions(&taken, fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(taken.join("notes.txt"), "mine").unwrap();
    let said = attach(&taken);
    assert!(said.contains("dedicated Bash data directory"), "{said}");
    assert_eq!(fs::read_dir(&taken).unwrap().count(), 1);
    assert_eq!(mode(&taken), 0o755);
    fs::rename(taken.join("notes.txt"), taken.join("journal.sqlite3")).unwrap();
    let said = attach(&taken);
    assert!(said.contains("separate from Kernel"), "{said}");
    // A daemon that cannot start says why at the client's end.
    let broken = trial.data();
    let taken = broken.join("orcharness-kerneld.sock");
    fs::create_dir_all(&taken).unwrap();
    File::create(broken.join("orcharness-bash.data")).unwrap();
    let said = attach(&broken);
    assert!(said.contains("in use"), "{said}");
    // One that serves the client of its standard streams answers no other.
    fs::remove_dir(&taken).unwrap();
    let mut only = trial
        .command(&["--stdio", "--data", broken.to_str().unwrap()])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        only.stdin.as_mut().unwrap(),
        r#"{{"id":1,"method":"server_version"}}"#
    )
    .unwrap();
    let mut line = String::new();
    let mut said_by_only = BufReader::new(only.stdout.take().unwrap());
    said_by_only.read_line(&mut line).unwrap();
    let said = attach(&broken);
    assert!(said.contains("answers no other client"), "{said}");
    drop(only.stdin.take());
    only.wait().unwrap();
}

/// `ssh` runs a command without the user's profile, where the folders of the engines are.
#[test]
fn the_engines_are_those_of_the_login_shell() {
    let trial = Trial::new(json!({}));
    let tools = trial.0.join("home/tools");
    fs::create_dir(&tools).unwrap();
    program(&tools.join("codex"), "#!/bin/sh\n");
    let shell = trial.0.join("shell");
    let profile = format!("PATH={}:$PATH", tools.display());
    program(
        &shell,
        // A profile that talks, and leaves a process that holds the pipe.
        &format!(
            "#!/bin/sh\n[ \"$1\" = -ilc ] || exit 1\necho Welcome\nsleep 60 &\n{profile}\neval \"$2\"\n"
        ),
    );
    let mut link = trial.attach_with(|command| {
        command
            .env("SHELL", &shell)
            .env("PATH", "/usr/bin:/bin")
            .env_remove("ORCHARNESS_BASH_CODEX")
            .env_remove("ORCHARNESS_KERNEL_NO_LOGIN_SHELL");
    });
    let engines = link.call("harness_engines", Value::Null);
    let codex = engines
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == "codex");
    assert_eq!(codex.unwrap()["enabled"], true, "{engines}");
}

/// Without Bubblewrap, or where the system refuses its namespaces.
#[cfg(target_os = "linux")]
#[test]
fn a_machine_without_its_sandbox_says_why_and_runs_nothing() {
    let trial = Trial::new(json!({"steps": [{"command": "touch ran"}, {"text": "Done."}]}));
    let refusing = trial.0.join("refusing");
    fs::create_dir(&refusing).unwrap();
    program(
        &refusing.join("bwrap"),
        "#!/bin/sh\necho 'No permissions to create a new namespace' >&2\nexit 1\n",
    );
    let path = std::env::join_paths(
        std::iter::once(refusing).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    );
    let mut link = trial.attach_with(|command| {
        command.env("PATH", path.unwrap());
    });
    let status = link.call("harness_status", Value::Null);
    assert_eq!(status["available"], false, "{status}");
    let reason = status["sandboxReason"].as_str().unwrap();
    assert!(
        reason.contains("Bubblewrap or user namespaces unavailable"),
        "{reason}"
    );
    link.reply("harness_start", trial.first("go"));
    link.idle();
    assert!(!trial.made("ran"));
}

#[test]
fn a_conversation_edit_and_a_new_turn_cannot_both_claim_the_same_prefix() {
    let trial = Trial::new(json!({"steps":[{"text":"First."}],"steps2":[{"text":"Second."}]}));
    let mut observer = trial.attach();
    observer.call("harness_start", trial.first("First request"));
    observer.idle();
    let mut writer = trial.attach();
    let mut editor = trial.attach();
    for client in [&mut writer, &mut editor] {
        client.call("server_version", Value::Null);
    }
    let mut next = trial.message("Second request");
    next["expectedConversationRevision"] = json!(0);
    writer.ask("harness_send", next);
    editor.ask(
        "harness_undo_conversation_turn",
        json!({"taskId":"t","expectedTurn":1,
        "expectedRevision":0,"files":"keep","idempotencyKey":"race"}),
    );
    let sent = writer.line();
    let edit = editor.line();
    assert!(edit["error"].is_null(), "{edit}");
    let outcome = &edit["result"];
    observer.idle();
    let view = observer.call("harness_conversation_history", json!({"taskId":"t"}));
    if sent["error"].is_null() {
        assert_eq!(outcome["status"], "refused");
        assert!(
            outcome["code"] == "top_changed" || outcome["code"] == "turn_running",
            "{outcome}"
        );
        assert_eq!(view["turns"], json!([1, 2]));
        assert_eq!(view["revision"], 0);
        assert!(view["redo"].is_null());
    } else {
        assert_eq!(
            sent["error"],
            "Bash conversation changed. Reload the session before sending."
        );
        assert_eq!(outcome["status"], "done");
        assert_eq!(view["turns"], json!([]));
        assert_eq!(view["revision"], 1);
        assert_eq!(view["redo"]["turn"], 1);
    }
}
