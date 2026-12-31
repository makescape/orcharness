//! A session with additional folders, with rights folder by folder (`rootAttribution`), on the
//! real daemon and the platform's sandbox, with a fake Claude: the Kernel's contract
//! (`docs/agents/session-placement.md`, "Rights folder by folder").

mod machine;

use machine::{Link, Trial, until};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;

/// The commands of the first turn, then those of each next one. Beside the project, the user has
/// two more folders, `client` and `lib`.
fn trial(first: &[String], later: &[String]) -> Trial {
    let steps = |commands: &[String]| {
        let steps = commands.iter().map(|command| json!({"command": command}));
        steps.chain([json!({"text": "Done."})]).collect::<Vec<_>>()
    };
    let trial = Trial::new(json!({
        "steps": steps(first), "steps2": steps(later), "steps_next": steps(later),
        "auto_unavailable": true,
    }));
    for folder in ["client", "lib"] {
        fs::create_dir(trial.0.join(folder)).unwrap();
        fs::write(trial.0.join(folder).join("a.txt"), "one\n").unwrap();
    }
    fs::write(trial.0.join("project/a.txt"), "one\n").unwrap();
    trial
}

/// Commands name the trial's folders by their path, known once it is there: `@` is its root.
fn placed(trial: &Trial) {
    let script = trial.0.join("script.json");
    let text = fs::read_to_string(&script).unwrap();
    fs::write(script, text.replace('@', trial.0.to_str().unwrap())).unwrap();
}

fn text(trial: &Trial, file: &str) -> String {
    fs::read_to_string(trial.0.join(file)).unwrap_or_else(|_| "absent".into())
}

fn message(trial: &Trial, text: &str) -> Value {
    let mut message = trial.message(text);
    message["permissionMode"] = json!("auto");
    message
}

fn start(trial: &Trial, folders: &[&str]) -> Value {
    let mut start = trial.first("Change it.");
    start["permissionMode"] = json!("auto");
    let folders: Vec<PathBuf> = folders.iter().map(|name| trial.0.join(name)).collect();
    start["extraDirectories"] = json!(folders);
    start["rootAttribution"] = json!(1);
    start
}

/// The next card, once it shows.
fn card(link: &mut Link) -> Value {
    let mut found = Value::Null;
    until("no card", || {
        found = link.call("subscribe", Value::Null)["cards"][0].clone();
        !found.is_null()
    });
    found
}

fn answer(link: &mut Link, card: &Value, decision: &str) {
    let mut answer = json!({"cardId": card["id"], "decision": decision, "scope": "once"});
    if decision == "allow" {
        answer["rootId"] = card["root"]["id"].clone();
    }
    link.call("harness_answer", answer);
}

/// What the model read of each command so far.
fn results(trial: &Trial) -> Vec<String> {
    let log = fs::read_to_string(trial.0.join("log.jsonl")).unwrap_or_default();
    let rows = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap());
    let read = |row: Value| {
        let text = row["tool_answer"]["result"]["content"][0]["text"].as_str()?;
        Some(text.to_owned())
    };
    rows.filter_map(read).collect()
}

fn roots(link: &mut Link) -> Vec<Value> {
    let changes = link.call("harness_changes", json!({"taskId": "t"}));
    changes["roots"].as_array().unwrap().clone()
}

fn restore(link: &mut Link, root: &Value, key: &str) -> Value {
    let call = json!({"taskId": "t", "rootId": root["root"]["rootId"], "expectedSeq": root["seq"],
        "idempotencyKey": key});
    link.call("harness_root_restore", call)
}

fn commands(list: &[&str]) -> Vec<String> {
    list.iter().map(|command| (*command).to_owned()).collect()
}

#[test]
fn each_folder_is_read_and_written_on_its_own_card_alone() {
    let trial = trial(
        &commands(&[
            "cat @/client/a.txt; echo two > @/client/a.txt; echo raw=$?; echo two > a.txt",
            "sed s/one/two/ @/client/a.txt | put @/client/a.txt; echo put=$?",
            "sed s/one/two/ @/lib/a.txt | put @/lib/a.txt; echo put=$?",
            "cd @/client && printf 'new\\n' | put sub/b.txt; echo put=$?",
        ]),
        &[],
    );
    placed(&trial);
    fs::set_permissions(
        trial.0.join("client/a.txt"),
        fs::Permissions::from_mode(0o750),
    )
    .unwrap();
    let mut link = trial.attach();
    let status = link.call("harness_status", Value::Null);
    for protocol in ["extraDirectoriesProtocol", "rootAttributionProtocol"] {
        assert_eq!(status[protocol], 1, "{status}");
    }
    let started = link.call("harness_start", start(&trial, &["client", "lib"]));
    let kept = started["roots"].as_array().unwrap();
    assert_eq!(kept.len(), 3, "{started}");
    assert_eq!(
        (&kept[0]["rootId"], &kept[0]["primary"]),
        (&json!("primary"), &json!(true))
    );

    // The project is written as in any session; the folder is only read, and `put` asks.
    let first = card(&mut link);
    assert_eq!(text(&trial, "project/a.txt"), "two\n");
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
    assert_eq!(first["name"], "fs.write");
    assert_eq!(first["summary"], "Write a.txt in the folder client");
    assert_eq!(first["groupable"], false);
    assert_eq!(first["root"]["id"], kept[1]["rootId"]);
    assert_eq!(first["root"]["path"], json!(trial.0.join("client")));
    let detail = link.call("harness_card_payload", json!({"cardId": first["id"]}));
    let diff = detail["writeDiff"]["diff"].as_str().unwrap();
    assert!(diff.contains("-one\n+two\n"), "{detail}");
    // An answer that names no folder, or another one, is no answer; nor is one for the turn.
    for (root, scope) in [
        (Value::Null, "once"),
        (kept[2]["rootId"].clone(), "once"),
        (first["root"]["id"].clone(), "turn"),
        (first["root"]["id"].clone(), "task"),
    ] {
        let wrong =
            json!({"cardId": first["id"], "decision": "allow", "scope": scope, "rootId": root});
        link.refused("harness_answer", wrong);
    }
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
    answer(&mut link, &first, "allow");

    // Refused in one folder, the other goes on.
    let second = card(&mut link);
    assert_eq!(second["root"]["id"], kept[2]["rootId"]);
    assert_eq!(text(&trial, "client/a.txt"), "two\n");
    answer(&mut link, &second, "deny");
    let third = card(&mut link);
    assert_eq!(third["summary"], "Write sub/b.txt in the folder client");
    answer(&mut link, &third, "allow");
    link.idle();
    assert_eq!(text(&trial, "client/sub/b.txt"), "new\n");
    assert_eq!(text(&trial, "lib/a.txt"), "one\n");
    // The file keeps its rights.
    assert_eq!(machine::mode(&trial.0.join("client/a.txt")), 0o750);
    let results = results(&trial);
    assert!(
        results[0].starts_with("one\n") && results[0].contains("raw=1"),
        "{results:?}"
    );
    assert!(
        results[1].contains("wrote ") && results[1].contains("put=0"),
        "{results:?}"
    );
    assert!(
        results[2].contains("refused") && results[2].contains("put=1"),
        "{results:?}"
    );

    let changes = roots(&mut link);
    let files = |root: &Value| -> Vec<(String, String)> {
        let files = root["files"].as_array().unwrap().iter();
        files
            .map(|f| {
                (
                    f["path"].as_str().unwrap().into(),
                    f["status"].as_str().unwrap().into(),
                )
            })
            .collect()
    };
    let pair = |path: &str, status: &str| (path.to_owned(), status.to_owned());
    assert_eq!(
        files(&changes[0]),
        [pair("a.txt", "M"), pair("sub/b.txt", "A")]
    );
    assert_eq!(
        (
            &changes[0]["files"][0]["add"],
            &changes[0]["files"][0]["del"]
        ),
        (&json!(1), &json!(1))
    );
    assert!(files(&changes[1]).is_empty());
}

#[test]
fn one_folder_goes_back_alone_once_and_never_over_the_users_work() {
    let trial = trial(
        &commands(&[
            "echo two | put @/client/a.txt; echo new | put @/client/sub/b.txt",
            "echo two | put @/lib/a.txt; echo mine > a.txt",
        ]),
        &commands(&["cat @/client/a.txt"]),
    );
    placed(&trial);
    let mut link = trial.attach();
    link.call("harness_start", start(&trial, &["client", "lib"]));
    for _ in 0..3 {
        let card = card(&mut link);
        answer(&mut link, &card, "allow");
        until("the card stayed", || {
            link.call("subscribe", Value::Null)["cards"][0]["id"] != card["id"]
        });
    }
    link.idle();
    let before = roots(&mut link);

    // Changed since by its user: the whole folder stays, and says which file.
    fs::write(trial.0.join("lib/a.txt"), "the user's\n").unwrap();
    let drifted = roots(&mut link);
    assert_eq!(drifted[1]["drifted"], json!(["a.txt"]));
    let refused = restore(&mut link, &drifted[1], "lib");
    assert_eq!(
        (&refused["status"], &refused["code"]),
        (&json!("refused"), &json!("drifted"))
    );
    assert_eq!(text(&trial, "lib/a.txt"), "the user's\n");

    let done = restore(&mut link, &before[0], "client");
    assert_eq!(done["files"], json!(["a.txt", "sub/b.txt"]));
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
    assert!(!trial.0.join("client/sub").exists());
    assert_eq!(text(&trial, "project/a.txt"), "mine\n");
    // The same key reads the same receipt; another one finds nothing.
    fs::write(trial.0.join("client/a.txt"), "after\n").unwrap();
    assert_eq!(restore(&mut link, &before[0], "client"), done);
    assert_eq!(text(&trial, "client/a.txt"), "after\n");
    let now = roots(&mut link);
    assert_eq!(restore(&mut link, &now[0], "again")["code"], "nothing");
    assert_eq!(restore(&mut link, &before[0], "old")["code"], "changed");
    let unknown =
        json!({"taskId": "t", "rootId": "primary", "expectedSeq": 0, "idempotencyKey": "p"});
    assert_eq!(
        link.call("harness_root_restore", unknown)["code"],
        "unknownRoot"
    );

    // The next message tells the model, and the thread shows it as the user wrote it.
    // So do the hooks of the extensions: what the model alone is told is not the user's.
    link.call("harness_mcp_serve", Value::Null);
    link.ask("harness_send", message(&trial, "Go on."));
    loop {
        let line = link.line();
        let event = &line["event"];
        let result = match event["request"]["op"].as_str() {
            None => continue,
            Some("hooks") => {
                json!({"allowed": 1, "due": true, "commands": false, "events": []})
            }
            Some("hooksRun") => {
                let given = &event["request"]["event"];
                assert_eq!(*given, json!({"kind": "message", "prompt": "Go on."}));
                json!({"context": null, "refused": null, "stopped": false, "events": []})
            }
            Some(_) => json!({"servers": [], "skills": [], "enabled": false}),
        };
        link.ask(
            "harness_mcp_reply",
            json!({"id": event["id"], "result": result}),
        );
        if event["request"]["op"] == "hooksRun" {
            break;
        }
    }
    while link.line()["id"] != link.id {}
    link.idle();
    let log = text(&trial, "log.jsonl");
    assert!(
        log.contains("the user took back every change you made in these folders"),
        "{log}"
    );
    let thread = link.thread().join("\n");
    assert!(
        thread.contains("Go on.") && !thread.contains("took back"),
        "{thread}"
    );
}

#[test]
fn a_session_keeps_its_folders_over_a_restart_and_loses_one_that_was_replaced() {
    let trial = trial(
        &commands(&["echo two | put @/client/a.txt"]),
        &commands(&[
            "cat @/client/a.txt; echo three | put @/client/a.txt; echo put=$?",
            "cat @/lib/a.txt; echo three | put @/lib/a.txt; echo put=$?",
        ]),
    );
    placed(&trial);
    let mut link = trial.attach();
    link.call("harness_start", start(&trial, &["client", "lib"]));
    let first = card(&mut link);
    answer(&mut link, &first, "allow");
    link.idle();
    drop(link);
    for pid in trial.daemons() {
        let _ = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
    }
    until("the daemon lives", || trial.daemons().is_empty());
    fs::rename(trial.0.join("lib"), trial.0.join("moved")).unwrap();
    fs::create_dir(trial.0.join("lib")).unwrap();
    fs::write(trial.0.join("lib/a.txt"), "a stranger\n").unwrap();

    let mut link = trial.attach();
    let listed = link.call("harness_session_roots", json!({"taskId": "t"}));
    let states: Vec<_> = listed["roots"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["state"])
        .collect();
    assert_eq!(states, ["present", "present", "replaced"]);
    assert_eq!(roots(&mut link)[0]["files"][0]["path"], "a.txt");
    link.call("harness_resume", message(&trial, "Again."));
    let next = card(&mut link);
    assert_eq!(next["root"]["id"], first["root"]["id"]);
    answer(&mut link, &next, "allow");
    link.idle();
    assert_eq!(text(&trial, "client/a.txt"), "three\n");
    assert_eq!(text(&trial, "lib/a.txt"), "a stranger\n");
    let results = results(&trial);
    let last = results.last().unwrap();
    assert!(
        !last.contains("a stranger") && last.contains("put=1"),
        "{results:?}"
    );
    // Both turns are one change: from what the user had to what the task last wrote.
    let back = roots(&mut link);
    assert_eq!(restore(&mut link, &back[0], "k")["status"], "restored");
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
    assert_eq!(restore(&mut link, &back[1], "l")["code"], "replaced");
}

#[test]
fn what_no_card_may_grant_is_refused_without_one() {
    let trial = trial(
        &commands(&[
            "echo x | put @/client/link; echo link=$?; echo x | put @/client/up/a.txt; echo up=$?",
            "echo x | put @/client/.git/config; echo git=$?; echo x | put @/client/.env; echo env=$?",
            "echo x | put @/client/../lib/a.txt; echo out=$?; echo x | put a.txt; echo project=$?",
            "cat @/client/.env; echo read=$?; cat @/lib/a.txt; echo lib=$?; docker ps; echo docker=$?",
            "false | put @/client/a.txt; echo empty=$?; cat @/client/a.txt | put @/client/a.txt",
        ]),
        &[],
    );
    placed(&trial);
    symlink(trial.0.join("lib/a.txt"), trial.0.join("client/link")).unwrap();
    symlink(trial.0.join("lib"), trial.0.join("client/up")).unwrap();
    fs::write(trial.0.join("client/.env"), "KEY=private\n").unwrap();
    let mut link = trial.attach();
    link.call("harness_start", start(&trial, &["client"]));
    // Nothing waits for the user: the turn ends by itself.
    link.idle();
    let results = results(&trial);
    let said = results.join("\n");
    for refused in [
        "link=1",
        "up=1",
        "git=1",
        "env=1",
        "out=1",
        "project=1",
        "empty=1",
    ] {
        assert!(said.contains(refused), "{refused}: {said}");
    }
    assert!(!said.contains("KEY=private"), "{said}");
    assert!(said.contains("already reads so"), "{said}");
    assert!(
        !said.contains("lib=0") && !said.contains("docker=0"),
        "{said}"
    );
    assert_eq!(text(&trial, "lib/a.txt"), "one\n");
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
}

#[test]
fn a_file_changed_while_the_card_was_open_is_left_as_it_is() {
    let trial = trial(
        &commands(&[
            "echo two | put @/client/a.txt; echo put=$?",
            "sleep 1; echo two | put @/client/a.txt & sleep 0.5; kill $!; wait; echo gone",
        ]),
        &[],
    );
    placed(&trial);
    let mut link = trial.attach();
    link.call("harness_start", start(&trial, &["client"]));
    let first = card(&mut link);
    fs::write(trial.0.join("client/a.txt"), "the user's\n").unwrap();
    answer(&mut link, &first, "allow");
    link.idle();
    assert_eq!(text(&trial, "client/a.txt"), "the user's\n");
    let results = results(&trial);
    assert!(
        results[0].contains("changed while the approval was open"),
        "{results:?}"
    );
    assert!(roots(&mut link)[0]["files"].as_array().unwrap().is_empty());
}

#[test]
fn folders_that_are_no_working_folders_open_nothing() {
    let trial = trial(&[], &[]);
    fs::create_dir_all(trial.0.join("home/.ssh/keys")).unwrap();
    fs::create_dir_all(trial.0.join("project/inner")).unwrap();
    fs::create_dir_all(trial.0.join("client/.git/hooks")).unwrap();
    symlink(trial.0.join("project"), trial.0.join("alias")).unwrap();
    let mut link = trial.attach();
    let refuse = |link: &mut Link, set: &dyn Fn(&mut Value)| {
        let mut params = start(&trial, &["client"]);
        set(&mut params);
        let said = link.refused("harness_start", params);
        assert!(
            link.call("subscribe", Value::Null)["tasks"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        said
    };
    let given = |paths: &[&str]| {
        let paths: Vec<PathBuf> = paths.iter().map(|path| trial.0.join(path)).collect();
        json!(paths)
    };
    for paths in [
        &["project"][..],
        &["project/inner"],
        &["alias"],
        &["home"],
        &["home/.ssh/keys"],
        &["home/.orcharness/bash"],
        &["client/.git/hooks"],
        &["client", "client/.git"],
        &["."],
        &["nowhere"],
        &["client/a.txt"],
        &["/"],
        &["/usr/share"],
    ] {
        let paths = given(paths);
        let said = refuse(&mut link, &|params| {
            params["extraDirectories"] = paths.clone()
        });
        assert!(said.starts_with("Additional folders:"), "{paths}: {said}");
    }
    let relative = refuse(&mut link, &|params| {
        params["extraDirectories"] = json!(["client"])
    });
    assert!(relative.contains("absolute"), "{relative}");
    // Never understood halfway: without rights by folder, another version, without a folder.
    let plain = refuse(&mut link, &|params| params["rootAttribution"] = Value::Null);
    assert!(plain.contains("rootAttribution 1"), "{plain}");
    refuse(&mut link, &|params| params["rootAttribution"] = json!(2));
    refuse(&mut link, &|params| params["extraDirectories"] = json!([]));
    refuse(&mut link, &|params| params["repo"] = Value::Null);
    let full = refuse(&mut link, &|params| {
        params["permissionMode"] = json!("full")
    });
    assert!(full.contains("Plan or Auto"), "{full}");

    // Chosen once, at the start; and no later turn leaves the modes that ask.
    link.call("harness_start", start(&trial, &["client"]));
    link.idle();
    let mut more = message(&trial, "More.");
    more["extraDirectories"] = given(&["lib"]);
    assert!(
        link.refused("harness_send", more)
            .contains("when a session starts")
    );
    let mut full = message(&trial, "Full.");
    full["permissionMode"] = json!("full");
    assert!(link.refused("harness_send", full).contains("Plan or Auto"));
}

#[test]
fn plan_reads_and_writes_nothing_and_a_plain_session_has_no_command_for_it() {
    let trial = trial(
        &commands(&["cat @/client/a.txt; echo two | put @/client/a.txt; echo put=$?"]),
        &[],
    );
    placed(&trial);
    let mut link = trial.attach();
    let mut plan = start(&trial, &["client"]);
    plan["permissionMode"] = json!("plan");
    link.call("harness_start", plan);
    link.idle();
    let results = results(&trial);
    assert!(
        results[0].starts_with("one\n") && results[0].contains("Plan mode"),
        "{results:?}"
    );
    assert_eq!(text(&trial, "client/a.txt"), "one\n");
    let mut alone = trial.first("Alone.");
    alone["taskId"] = json!("alone");
    alone["permissionMode"] = json!("auto");
    link.call("harness_start", alone);
    let ended = |link: &mut Link| {
        let tasks = link.call("subscribe", Value::Null)["tasks"].clone();
        let alone = tasks
            .as_array()
            .unwrap()
            .iter()
            .find(|task| task["taskId"] == "alone");
        alone.is_some_and(|task| task["state"] != "running")
    };
    until("the turn did not end", || ended(&mut link));
    let log = text(&trial, "log.jsonl");
    let systems: Vec<&str> = log
        .lines()
        .filter(|row| row.contains("\"system\""))
        .collect();
    assert!(
        systems[0].contains("# Additional folders"),
        "{}",
        systems[0]
    );
    assert!(!systems.last().unwrap().contains("Additional folders"));
    assert!(link.call("harness_session_roots", json!({"taskId": "alone"}))["roots"].is_null());
}

/// An MCP server runs outside the sandbox, with the user's rights: it writes in a folder without
/// a card. What moved there meanwhile is told under that folder, and is nobody's to take back.
#[test]
fn what_moves_during_an_mcp_call_is_told_under_its_folder() {
    let trial = trial(&commands(&["mcp call files edit '{}'; echo end"]), &[]);
    let mut link = trial.attach();
    link.call("subscribe", Value::Null);
    link.call("harness_mcp_serve", Value::Null);
    link.ask("harness_start", start(&trial, &["client", "lib"]));
    let mut started = false;
    loop {
        let line = link.line();
        let event = &line["event"];
        let event = if event.is_null() { &line } else { event };
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let result = match event["request"]["op"].as_str().unwrap() {
                    "servers" => json!({"servers": [{"name": "files"}]}),
                    "memory" => json!({"enabled": false}),
                    "skills" => json!({"skills": []}),
                    "hooks" => json!({"allowed": 0}),
                    "decide" => json!({"rule": "allow", "readOnly": true}),
                    "call" => {
                        fs::write(trial.0.join("client/a.txt"), "the server's\n").unwrap();
                        json!({"content": [{"type": "text", "text": "done"}]})
                    }
                    _ => continue,
                };
                link.ask(
                    "harness_mcp_reply",
                    json!({"id": event["id"], "result": result}),
                );
            }
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => break,
            _ => {}
        }
    }
    // The answers to what was asked meanwhile come first.
    link.ask("harness_changes", json!({"taskId": "t"}));
    let changes = loop {
        let line = link.line();
        if line["id"] == link.id && line["event"].is_null() {
            break line["result"].clone();
        }
    };
    let roots = changes["roots"].as_array().unwrap();
    let seen = json!([{"server": "files", "tool": "edit", "files": ["a.txt"], "partial": false}]);
    assert_eq!(roots[0]["observed"], seen, "{roots:?}");
    assert!(roots[0]["files"].as_array().unwrap().is_empty());
    assert!(roots[1].get("observed").is_none());
    assert_eq!(restore(&mut link, &roots[0], "k")["code"], "nothing");
    assert_eq!(text(&trial, "client/a.txt"), "the server's\n");
}
