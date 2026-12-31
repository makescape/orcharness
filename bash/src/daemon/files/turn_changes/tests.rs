use crate::daemon::{Daemon, Output, State, Writer, fixture_session, message};
use serde_json::json;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Condvar, Mutex, atomic::AtomicBool};

fn open(tag: &str) -> (Arc<Daemon>, Arc<Writer>, PathBuf, crate::agent::RunDir) {
    let (mut original, guard) = fixture_session(tag);
    let data = original.runs.canonicalize().unwrap().join("data");
    original.runs = data.join("run");
    fs::create_dir_all(&original.runs).unwrap();
    let folder = original.folder.canonicalize().unwrap();
    assert!(
        Command::new("git")
            .current_dir(&folder)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    original.folder.clone_from(&folder);
    original.origin.clone_from(&folder);
    original.folder_identity = super::super::fingerprint(&folder);
    original.created = 42;
    original.created_ms = 876;
    original.turns = 1;
    original.entries.push(message("user", 1, "First"));
    let output = Arc::new(Writer::new(Output::Stdio(
        fs::File::create(data.join("rpc")).unwrap(),
    )));
    let daemon = Arc::new(Daemon {
        org: Default::default(),
        data,
        state: Mutex::new(State::default()),
        settled: Condvar::new(),
        ending: AtomicBool::new(false),
    });
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .insert("t".into(), original);
    (daemon, output, folder, guard)
}

#[test]
fn an_unmeasured_turn_is_not_the_diff_from_the_first_commit() {
    let (daemon, writer, project, _guard) = open("turn-changes-cold");
    fs::write(project.join("receipt.py"), b"price = 65\n").unwrap();
    let session = daemon
        .request("harness_changes", &json!({"taskId":"t"}), &writer)
        .unwrap();
    assert_eq!(session["files"][0]["path"], "receipt.py");
    assert_eq!(
        session["turnChanges"],
        json!({
            "created":42, "createdMs":876, "available":[], "latest":1
        })
    );
    assert!(
        daemon
            .request(
                "harness_turn_changes",
                &json!({"taskId":"t","turn":1,"created":42,"createdMs":876}),
                &writer
            )
            .is_err()
    );
}

fn read(turn: u32) -> serde_json::Value {
    json!({"taskId":"t","turn":turn,"created":42,"createdMs":876})
}

#[cfg(target_os = "macos")]
fn retention(turn: u32, retain: bool, revision: u64) -> serde_json::Value {
    let mut call = read(turn);
    call["retain"] = json!(retain);
    call["expectedRevision"] = json!(revision);
    call
}

#[cfg(target_os = "macos")]
fn measured(tag: &str, count: usize) -> (Arc<Daemon>, Arc<Writer>, PathBuf, crate::agent::RunDir) {
    let (daemon, writer, project, guard) = open(tag);
    let path = project.join("remise.py");
    let stop = AtomicBool::new(false);
    crate::os::set_private_dir(&daemon.data).unwrap();
    assert!(daemon.retention_supported(&writer));
    for (turn, text) in [
        (1, "price = 80\n"),
        (2, "price = 70\n"),
        (3, "price = 60\n"),
    ]
    .into_iter()
    .take(count)
    {
        {
            let mut state = daemon.state.lock().unwrap();
            let s = state.sessions.get_mut("t").unwrap();
            crate::os::set_private_dir(&s.runs).unwrap();
            if turn > 1 {
                s.turns = turn;
                s.entries.push(message("user", turn, "Next"));
            }
            s.turn_events
                .push(json!({"taskId":"t","kind":"turn.started",
                "turn":turn,"seq":42+turn,"tsMs":876+turn}));
            s.save("t").unwrap();
        }
        let before = daemon.before_turn("t", turn, &stop).unwrap();
        fs::write(&path, text).unwrap();
        daemon.after_turn("t", before, &stop);
    }
    (daemon, writer, project, guard)
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_only_the_requested_measurement_survives_reopening() {
    let (daemon, writer, project, _guard) = measured("retained-prices", 2);
    let path = project.join("remise.py");
    let show = |turn| daemon.request("harness_turn_changes", &read(turn), &writer);
    let change = |keep, rev| {
        daemon.request(
            "harness_set_turn_retention",
            &retention(2, keep, rev),
            &writer,
        )
    };
    let reopen = || {
        *daemon.state.lock().unwrap() = crate::daemon::read_sessions(&daemon.data).unwrap();
    };
    let expected = show(2).unwrap();
    assert!(show(1).is_ok());
    let receipt = change(true, 0).unwrap();
    assert_eq!(receipt["retained"], true);
    assert_eq!(receipt["revision"], 1);
    fs::write(&path, "price = 65\n").unwrap();
    for _ in 0..2 {
        reopen();
        assert!(show(1).is_err());
        assert_eq!(show(2).unwrap(), expected);
        assert_eq!(change(true, 0).unwrap(), receipt);
    }
    assert!(change(false, 0).is_err());
    let forgotten = change(false, 1).unwrap();
    assert_eq!(forgotten["retained"], false);
    reopen();
    assert_eq!(change(false, 1).unwrap(), forgotten);
    assert!(change(true, 0).is_err());
    assert!(show(2).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "price = 65\n");
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_no_ambiguous_decision_or_excess_report() {
    let (daemon, writer, project, _guard) = measured("retained-guards", 3);
    let save = |call| daemon.request("harness_set_turn_retention", &call, &writer);
    for (key, wrong) in [
        ("taskId", json!("other")),
        ("created", json!(44)),
        ("createdMs", json!(877)),
        ("turn", json!(4)),
        ("path", json!("other")),
        ("retain", json!(1)),
        ("expectedRevision", json!(1)),
    ] {
        let mut call = retention(1, true, 0);
        call[key] = wrong;
        assert!(save(call).is_err());
    }
    {
        let mut state = daemon.state.lock().unwrap();
        let session = state.sessions.get_mut("t").unwrap();
        session.state = "running";
    }
    assert!(save(retention(1, true, 0)).is_err());
    {
        let mut state = daemon.state.lock().unwrap();
        let session = state.sessions.get_mut("t").unwrap();
        session.state = "idle";
        session.turn_events.push(session.turn_events[0].clone());
    }
    assert!(save(retention(1, true, 0)).is_err());
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut("t")
        .unwrap()
        .turn_events
        .pop();
    assert!(save(retention(1, true, 0)).is_ok());
    assert!(save(retention(2, true, 1)).is_ok());
    assert!(save(retention(3, true, 2)).is_err());
    assert!(
        daemon
            .request("harness_turn_changes", &read(3), &writer)
            .is_ok()
    );
    assert!(save(retention(1, false, 2)).is_ok());
    assert!(save(retention(3, true, 3)).is_ok());
    let record = fs::read_to_string(daemon.data.join("run/session.json")).unwrap();
    assert!(!record.contains("price =") && !record.contains("remise.py"));
    let mut state = daemon.state.lock().unwrap();
    let hidden = state.sessions.get_mut("t").unwrap().entries.pop().unwrap();
    drop(state);
    assert!(
        daemon
            .request("harness_turn_changes", &read(3), &writer)
            .is_err()
    );
    assert!(save(retention(3, true, 3)).is_err());
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut("t")
        .unwrap()
        .entries
        .push(hidden);
    let prior = project.with_file_name("previous");
    fs::rename(&project, prior).unwrap();
    fs::create_dir(&project).unwrap();
    assert!(
        daemon
            .request("harness_turn_changes", &read(3), &writer)
            .is_err()
    );
    assert!(save(retention(3, true, 3)).is_err());
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_private_report_tampering_never_falls_back_to_memory_or_project() {
    let (daemon, writer, _, _guard) = measured("retained-private", 1);
    let save = |keep, revision| {
        daemon.request(
            "harness_set_turn_retention",
            &retention(1, keep, revision),
            &writer,
        )
    };
    let show = || daemon.request("harness_turn_changes", &read(1), &writer);
    let runs = daemon.data.join("run");
    let file = runs.join("turn-report-0.json");
    let other = runs.join("other");
    fs::write(&other, "unchanged").unwrap();
    crate::os::link(&other, &file).unwrap();
    assert!(save(true, 0).is_err());
    fs::remove_file(&file).unwrap();
    save(true, 0).unwrap();
    let bytes = fs::read_to_string(&file).unwrap();
    assert!(bytes.contains("price = 80"));
    fs::write(&file, bytes.replace("price = 80", "price = 90")).unwrap();
    assert!(show().is_err());
    assert!(save(true, 0).is_err());
    fs::write(&file, bytes).unwrap();
    let alias = runs.join("alias");
    fs::hard_link(&file, &alias).unwrap();
    assert!(show().is_err());
    assert!(save(false, 1).is_err());
    fs::remove_file(&alias).unwrap();
    assert!(show().is_ok());
    fs::rename(&file, &alias).unwrap();
    crate::os::link(&other, &file).unwrap();
    assert!(show().is_err());
    assert!(save(false, 1).is_err());
    assert_eq!(fs::read_to_string(other).unwrap(), "unchanged");
    assert!(file.is_symlink() && alias.is_file());
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_a_newer_receipt_is_not_an_orphan_or_a_valid_grant() {
    let (daemon, writer, _, _guard) = measured("retained-future", 1);
    let save = || {
        daemon.request(
            "harness_set_turn_retention",
            &retention(1, true, 0),
            &writer,
        )
    };
    save().unwrap();
    let runs = daemon.data.join("run");
    let path = runs.join("session.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record["turnRetention"]["version"] = json!(2);
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    *daemon.state.lock().unwrap() = crate::daemon::read_sessions(&daemon.data).unwrap();
    assert!(runs.join("turn-report-0.json").is_file());
    assert!(save().is_err());
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    daemon.state.lock().unwrap().sessions["t"]
        .save("t")
        .unwrap();
    let after: serde_json::Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    assert_eq!(after["turnRetention"], record["turnRetention"]);
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_concurrent_decisions_consume_exactly_one_revision() {
    let (daemon, writer, _, _guard) = measured("retained-race", 2);
    let save = |turn| {
        daemon.request(
            "harness_set_turn_retention",
            &retention(turn, true, 0),
            &writer,
        )
    };
    let (one, two) = std::thread::scope(|scope| {
        let a = scope.spawn(|| save(1));
        let b = scope.spawn(|| save(2));
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_ne!(one.is_ok(), two.is_ok());
    let (winner, loser, receipt) = if let Ok(receipt) = one {
        (1, 2, receipt)
    } else {
        (2, 1, two.unwrap())
    };
    assert_eq!(save(winner).unwrap(), receipt);
    assert!(save(loser).is_err());
    let index = daemon
        .request("harness_changes", &json!({"taskId":"t"}), &writer)
        .unwrap();
    assert_eq!(
        index["turnChanges"]["retention"],
        json!({"revision":1,"retained":[winner]})
    );
    assert!(
        daemon
            .request("harness_turn_changes", &read(loser), &writer)
            .is_ok()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_an_orphan_is_purged_but_an_unrelated_private_file_is_untouched() {
    let (daemon, writer, _, _guard) = measured("retained-orphan", 1);
    daemon
        .request(
            "harness_set_turn_retention",
            &retention(1, true, 0),
            &writer,
        )
        .unwrap();
    let runs = daemon.data.join("run");
    let report = runs.join("turn-report-0.json");
    let other = runs.join("turn-report-1.json");
    let duplicate = fs::read(&report).unwrap();
    fs::write(&other, &duplicate).unwrap();
    crate::os::set_private_file(&other).unwrap();
    // A daemon predating retention may write a new session without receipts.
    let path = runs.join("session.json");
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("turnRetention");
    fs::write(&path, serde_json::to_vec(&record).unwrap()).unwrap();
    *daemon.state.lock().unwrap() = crate::daemon::read_sessions(&daemon.data).unwrap();
    assert!(!report.exists());
    assert_eq!(fs::read(&other).unwrap(), duplicate);
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_incomplete_report_is_purged_before_reopening() {
    let (daemon, writer, _, _guard) = measured("retained-incomplete", 1);
    daemon
        .request(
            "harness_set_turn_retention",
            &retention(1, true, 0),
            &writer,
        )
        .unwrap();
    let report = daemon.data.join("run/turn-report-0.json");
    // The session receipt reached disk. The daemon stopped before the last byte.
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&report)
        .unwrap();
    file.set_len(file.metadata().unwrap().len() - 1).unwrap();
    drop(file);
    *daemon.state.lock().unwrap() = crate::daemon::read_sessions(&daemon.data).unwrap();
    assert!(!report.exists());
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    let session = daemon
        .request("harness_changes", &json!({"taskId":"t"}), &writer)
        .unwrap();
    assert_eq!(session["turnChanges"]["available"], json!([]));
}

#[cfg(target_os = "macos")]
#[test]
fn dev_ins_265_expired_report_is_purged_before_reopening() {
    let (daemon, writer, _, _guard) = measured("retained-expiry", 1);
    let save = || {
        daemon.request(
            "harness_set_turn_retention",
            &retention(1, true, 0),
            &writer,
        )
    };
    save().unwrap();
    let path = daemon.data.join("run/session.json");
    let mut receipt: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    receipt["turnRetention"]["reports"][0]["at"] = json!(1);
    fs::write(&path, serde_json::to_vec(&receipt).unwrap()).unwrap();
    *daemon.state.lock().unwrap() = crate::daemon::read_sessions(&daemon.data).unwrap();
    assert!(!daemon.data.join("run/turn-report-0.json").exists());
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    assert!(save().is_err());
}

#[test]
fn the_two_prices_do_not_follow_a_later_manual_edit_or_a_reused_folder() {
    let (daemon, writer, project, _guard) = open("turn-changes-prices");
    let stop = AtomicBool::new(false);
    let price = project.join("remise.py");
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(&price, "def remise(prix):\n    return prix * 0.80\n").unwrap();
    daemon.after_turn("t", before, &stop);
    {
        let mut state = daemon.state.lock().unwrap();
        let s = state.sessions.get_mut("t").unwrap();
        s.entries.push(message("user", 2, "Second"));
        s.turns = 2;
    }
    let before = daemon.before_turn("t", 2, &stop).unwrap();
    fs::write(&price, "def remise(prix):\n    return prix * 0.70\n").unwrap();
    daemon.after_turn("t", before, &stop);
    fs::write(&price, "def remise(prix):\n    return prix * 0.65\n").unwrap();
    let changes = |params| daemon.request("harness_turn_changes", &params, &writer);
    let index = || {
        daemon
            .request("harness_changes", &json!({"taskId":"t"}), &writer)
            .unwrap()["turnChanges"]
            .clone()
    };
    assert_eq!(
        index(),
        json!({"created":42,"createdMs":876,"latest":2,"available":[1,2]})
    );
    let first = changes(read(1)).unwrap();
    assert_eq!(first["files"][0]["add"], 2);
    assert_eq!(first["files"][0]["status"], "A");
    let second = changes(read(2)).unwrap();
    assert_eq!(
        second["files"],
        json!([{
            "path":"remise.py", "add":1, "del":1, "status":"M", "binary":false,
            "lines":[
                {"a":1,"b":1,"kind":" ","text":"def remise(prix):"},
                {"a":2,"b":null,"kind":"-","text":"    return prix * 0.80"},
                {"a":null,"b":2,"kind":"+","text":"    return prix * 0.70"}
            ]
        }])
    );
    for (field, invalid) in [
        ("turn", json!(0)),
        ("turn", json!(3)),
        ("created", json!(41)),
        ("createdMs", json!(875)),
        ("taskId", json!("other")),
        ("path", json!("ignored")),
    ] {
        let mut bad = read(2);
        bad[field] = invalid;
        assert!(changes(bad).is_err());
    }
    let last = daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut("t")
        .unwrap()
        .entries
        .pop()
        .unwrap();
    assert_eq!(index()["available"], json!([1]));
    assert_eq!(index()["latest"], 1);
    assert!(changes(read(2)).is_err());
    daemon
        .state
        .lock()
        .unwrap()
        .sessions
        .get_mut("t")
        .unwrap()
        .entries
        .push(last);
    assert_eq!(second, changes(read(2)).unwrap());
    assert_eq!(
        fs::read_to_string(&price).unwrap(),
        "def remise(prix):\n    return prix * 0.65\n"
    );
    assert!(!project.join(".git/index").exists());
    fs::rename(&project, project.with_file_name("original")).unwrap();
    fs::create_dir(&project).unwrap();
    assert!(changes(read(2)).is_err());
    assert!(daemon.before_turn("t", 2, &stop).is_none());
}

#[test]
fn no_links_private_data_ignored_files_attachments_or_repository_contents_are_retained() {
    use std::os::unix::fs::symlink;
    let (daemon, writer, project, _guard) = open("turn-changes-bounds");
    let stop = AtomicBool::new(false);
    fs::write(project.join(".gitignore"), "ignored\n").unwrap();
    fs::write(project.join("gone"), "one\ntwo\n").unwrap();
    let nested = project.join("library b/dépôt");
    fs::create_dir_all(&nested).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&nested)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::remove_file(project.join("gone")).unwrap();
    fs::create_dir(project.join(".orcharness-attachments")).unwrap();
    for path in [
        "ignored",
        ".env",
        ".ENV.local",
        ".orcharness-attachments/article",
        "library b/dépôt/deep",
    ] {
        fs::write(project.join(path), "not shown").unwrap();
    }
    let outside = project.with_file_name("outside");
    fs::write(&outside, "not shown").unwrap();
    symlink(&outside, project.join("link")).unwrap();
    fs::hard_link(&outside, project.join("hard")).unwrap();
    fs::write(project.join("empty"), "").unwrap();
    fs::write(project.join("opaque"), b"\0not shown").unwrap();
    fs::write(project.join("large"), vec![b'a'; (1 << 20) + 1]).unwrap();
    daemon.after_turn("t", before, &stop);
    let value = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    let names: Vec<_> = value["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["empty", "gone", "opaque"]);
    assert_eq!(value["files"][1]["del"], 2);
    assert_eq!(value["files"][2]["binary"], true);
    assert_eq!(value["files"][2]["lines"], json!([]));
    assert!(!value.to_string().contains("not shown"));
    assert!(value["omitted"].as_u64().unwrap() >= 3);
    daemon.state.lock().unwrap().comparisons.forget("t");
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
}

#[test]
fn a_new_ignore_rule_does_not_turn_still_present_files_into_deletions() {
    let (daemon, writer, project, _guard) = open("turn-changes-ignore");
    let stop = AtomicBool::new(false);
    fs::create_dir(project.join("notes")).unwrap();
    fs::create_dir(project.join("out")).unwrap();
    fs::write(project.join("notes/hidden"), "old note outside the diff").unwrap();
    fs::write(project.join("out/removed"), "visible deletion").unwrap();
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(project.join(".gitignore"), "notes/\nout/\n").unwrap();
    fs::remove_file(project.join("out/removed")).unwrap();
    fs::remove_dir(project.join("out")).unwrap();
    daemon.after_turn("t", before, &stop);
    let response = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    assert!(!response.to_string().contains("old note outside the diff"));
    assert_eq!(response["files"].as_array().unwrap().len(), 2);
    assert_eq!(response["files"][1]["path"], "out/removed");
    assert_eq!(response["files"][1]["status"], "D");
    assert_eq!(response["omitted"], 1);
}

#[test]
fn dev_ins_196_unignoring_an_old_file_is_not_a_creation() {
    let (daemon, writer, project, _guard) = open("turn-changes-unignore");
    let stop = AtomicBool::new(false);
    let prices = project.join("gamme-prix");
    fs::create_dir(&prices).unwrap();
    fs::write(prices.join(".gitignore"), "ancien.txt\nautre.txt\n").unwrap();
    fs::write(prices.join("ancien.txt"), "DIX-AVANT-LE-TOUR\n").unwrap();
    fs::write(prices.join("autre.txt"), "still ignored").unwrap();
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(prices.join(".gitignore"), "autre.txt\n").unwrap();
    daemon.after_turn("t", before, &stop);
    let report = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    assert!(!report.to_string().contains("DIX-AVANT-LE-TOUR"));
    assert!(!report.to_string().contains("still ignored"));
    assert_eq!(report["files"].as_array().unwrap().len(), 1);
    assert_eq!(report["files"][0]["path"], "gamme-prix/.gitignore");
    assert_eq!(report["files"][0]["del"], 1);
    assert_eq!(report["omitted"], 1);
}

#[test]
fn dev_ins_196_an_ignored_directory_does_not_spend_the_read_budget_or_hide_a_new_file() {
    let (daemon, writer, project, _guard) = open("turn-changes-whole-directory");
    let stop = AtomicBool::new(false);
    fs::write(project.join(".gitignore"), "archives/\n").unwrap();
    let archived = project.join("archives/old");
    fs::create_dir_all(&archived).unwrap();
    // Reading these files after dropping the rule would exhaust a whole observation.
    for i in 0..9 {
        fs::File::create(archived.join(format!("{i}.txt")))
            .unwrap()
            .set_len(1 << 20)
            .unwrap();
    }
    let (_, ignored) = crate::changes::turn_paths(&project, true, &Default::default()).unwrap();
    assert_eq!(ignored, b"archives/\0");
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::remove_file(project.join(".gitignore")).unwrap();
    fs::write(
        project.join("archives2.txt"),
        format!("{}fin", "++ligne\n".repeat(5999)),
    )
    .unwrap();
    daemon.after_turn("t", before, &stop);
    let report = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    let files = report["files"].as_array().unwrap();
    assert_eq!(files.len(), 2);
    assert_eq!(files[0]["path"], ".gitignore");
    assert_eq!(files[1]["path"], "archives2.txt");
    assert_eq!(files[1]["add"], 6000);
    assert_eq!(files[1]["lines"][5999]["b"], 6000);
    assert_eq!(files[1]["lines"][5999]["text"], "fin");
    assert_eq!(report["omitted"], 9);
}

#[test]
fn dev_ins_196_nested_rules_exceptions_and_embedded_repositories() {
    let (daemon, writer, project, _guard) = open("turn-changes-ignored-exceptions");
    let stop = AtomicBool::new(false);
    fs::write(project.join(".gitignore"), "*.txt\n").unwrap();
    let mixed = project.join("lots/mixed");
    let repo = project.join("lots/depot");
    fs::create_dir_all(&mixed).unwrap();
    fs::create_dir(&repo).unwrap();
    assert!(
        Command::new("git")
            .current_dir(&repo)
            .args(["init", "-q"])
            .status()
            .unwrap()
            .success()
    );
    fs::write(repo.join("nested.txt"), "nested content").unwrap();
    fs::write(mixed.join(".gitignore"), "!show.txt\n").unwrap();
    fs::write(mixed.join("show.txt"), "before\n").unwrap();
    fs::write(mixed.join("hidden.txt"), "before original\n").unwrap();
    let (visible, ignored) =
        crate::changes::turn_paths(&project, true, &Default::default()).unwrap();
    for paths in [visible, ignored] {
        assert!(!String::from_utf8(paths).unwrap().contains("nested.txt"));
    }
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(mixed.join(".gitignore"), "!*.txt\n").unwrap();
    fs::write(mixed.join("show.txt"), "after\n").unwrap();
    fs::write(repo.join("nested.txt"), "new nested content").unwrap();
    daemon.after_turn("t", before, &stop);
    let report = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    assert!(!report.to_string().contains("before original"));
    assert!(!report.to_string().contains("nested"));
    assert_eq!(report["files"].as_array().unwrap().len(), 2);
    assert_eq!(report["files"][1]["path"], "lots/mixed/show.txt");
    assert_eq!(report["files"][1]["status"], "M");
    assert_eq!(report["omitted"], 1);
}

#[test]
fn dev_ins_196_untracked_parent_and_local_git_exclusion_do_not_hide_siblings() {
    let (daemon, writer, project, _guard) = open("turn-changes-ignore-local");
    let stop = AtomicBool::new(false);
    fs::create_dir(project.join("notes")).unwrap();
    fs::write(project.join(".git/info/exclude"), "*.bak\n").unwrap();
    fs::write(project.join("notes/old.bak"), "old backup\n").unwrap();
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(project.join(".git/info/exclude"), "").unwrap();
    fs::write(project.join("notes/new.txt"), "actual addition\n").unwrap();
    daemon.after_turn("t", before, &stop);
    let report = daemon
        .request("harness_turn_changes", &read(1), &writer)
        .unwrap();
    assert!(!report.to_string().contains("old backup"));
    assert_eq!(report["files"].as_array().unwrap().len(), 1);
    assert_eq!(report["files"][0]["path"], "notes/new.txt");
    assert_eq!(report["omitted"], 1);
}

#[test]
fn dev_ins_196_an_incomplete_git_inventory_never_establishes_a_new_file() {
    let (daemon, writer, project, _guard) = open("turn-changes-unreadable-index");
    let stop = AtomicBool::new(false);
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(project.join(".git/index"), "incomplete index").unwrap();
    fs::write(project.join("new.txt"), "unconfirmed").unwrap();
    daemon.after_turn("t", before, &stop);
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    assert!(daemon.before_turn("t", 1, &stop).is_none());
}

#[test]
fn active_slots_and_recent_measurements_are_bounded_and_reusable() {
    let (daemon, writer, project, _guard) = open("turn-changes-bounds-active");
    let stop = AtomicBool::new(false);
    let mut held: Vec<_> = (0..super::MAX_ACTIVE)
        .map(|_| daemon.before_turn("t", 1, &stop).unwrap())
        .collect();
    assert!(daemon.before_turn("t", 1, &stop).is_none());
    held.pop();
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    drop(held);
    fs::write(project.join("prices"), "eight").unwrap();
    daemon.after_turn("t", before, &stop);
    let mut state = daemon.state.lock().unwrap();
    for n in 2..=(super::RECENT + 2) {
        let s = state.sessions.get_mut("t").unwrap();
        s.turns = n;
        s.entries.push(message("user", n, "Another"));
        let report = super::TurnChanges {
            task_id: "t".into(),
            created: 42,
            created_ms: 876,
            turn: n as u32,
            repo: project.to_str().unwrap().into(),
            files: Vec::new(),
            omitted: 0,
        };
        state.comparisons.keep(report, 128);
    }
    let index = state
        .comparisons
        .index("t", &state.sessions["t"], false)
        .unwrap();
    assert_eq!(index.available.len(), super::RECENT);
    assert_eq!(index.available.first(), Some(&3));
    assert_eq!(index.available.last(), index.latest.as_ref());
    drop(state);
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    assert!(
        daemon
            .request("harness_turn_changes", &read(3), &writer)
            .is_ok()
    );
}

#[test]
fn interrupted_measurements_never_leave_a_report() {
    let (daemon, writer, project, _guard) = open("turn-changes-cut");
    let stop = AtomicBool::new(false);
    let before = daemon.before_turn("t", 1, &stop).unwrap();
    fs::write(project.join("new"), "abc").unwrap();
    stop.store(true, std::sync::atomic::Ordering::Release);
    daemon.after_turn("t", before, &stop);
    assert!(
        daemon
            .request("harness_turn_changes", &read(1), &writer)
            .is_err()
    );
    assert!(daemon.before_turn("t", 1, &stop).is_none());
}
