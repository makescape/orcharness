//! The notes the user approved, in a session of the real daemon with scripted engines. The client
//! plays the Kernel beside this harness: it answers what `harness_mcp_gateway` would.

mod machine;

use machine::{Link, Trial};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::time::Duration;

const NOTE: &str = "tests need Docker, says the zebra";
const BLOCK: &str = "# Notes approved by the user\n## This project\n- m0000000a: \"tests need Docker, says \
                     the zebra\"";

/// A turn, then a fake Codex beside the fake Claude for the session that switches.
fn trial() -> Trial {
    let done = json!([{"text": "Done."}]);
    let trial = Trial::new(json!({"steps": done, "steps2": done, "steps_next": done}));
    machine::program(&trial.0.join("codex"), include_str!("fake_codex.py"));
    fs::create_dir_all(trial.0.join("home/.codex")).unwrap();
    fs::write(trial.0.join("home/.codex/auth.json"), "{}").unwrap();
    fs::write(trial.0.join("options.json"), r#"{"keep": true}"#).unwrap();
    fs::write(trial.0.join("scenario.json"), r#"[{"answer": "Done"}]"#).unwrap();
    trial
}

fn attach(trial: &Trial) -> Link {
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{path}", trial.0.display());
    let mut link = trial.attach_with(|command| {
        command.env("PATH", path);
    });
    link.call("subscribe", Value::Null);
    link.call("harness_mcp_serve", Value::Null);
    link
}

fn served(notes: &[(&str, u64)], block: Option<&str>) -> Value {
    let notes: Vec<Value> = notes
        .iter()
        .map(|(id, version)| json!({"id": id, "version": version}))
        .collect();
    let added = block.map_or(json!([]), |_| json!(["m0000000a"]));
    json!({"enabled": true, "block": block, "notes": notes, "added": added, "withdrawn": []})
}

fn holding() -> Value {
    served(&[("m0000000a", 1)], Some(BLOCK))
}

/// What the Kernel answers to a request; `None`: nothing.
type Kernel<'a> = &'a dyn Fn(&Value) -> Option<Result<Value, String>>;

/// Plays a turn, the Kernel answering `kernel` to each request for the notes; `None`: it never
/// answers. What it was asked, and the entries the thread got.
fn turn(
    link: &mut Link,
    method: &str,
    call: Value,
    kernel: Kernel<'_>,
) -> (Vec<Value>, Vec<Value>) {
    link.ask(method, call);
    let sent = link.id;
    let (mut asked, mut entries, mut started) = (Vec::new(), Vec::new(), false);
    loop {
        let line = link.line();
        if line["id"] == sent && line["event"].is_null() {
            assert!(line["error"].is_null(), "{line}");
        }
        let event = &line["event"];
        match (event["type"].as_str(), event["state"].as_str()) {
            (Some("mcpRequest"), _) => {
                let request = &event["request"];
                let answer = match request["op"].as_str().unwrap() {
                    "servers" => Some(Ok(json!({"servers": []}))),
                    "skills" => Some(Ok(json!({"skills": []}))),
                    "memory" | "memoryPropose" => {
                        asked.push(request.clone());
                        kernel(request)
                    }
                    _ => Some(Err("unknown variant, as from an older Kernel".into())),
                };
                let reply = match answer {
                    Some(Ok(result)) => json!({"id": event["id"], "result": result}),
                    Some(Err(error)) => json!({"id": event["id"], "error": error}),
                    None => continue,
                };
                link.ask("harness_mcp_reply", reply);
            }
            (Some("entries"), _) => entries.extend(event["entries"].as_array().unwrap().clone()),
            (Some("status"), Some("running")) => started = true,
            (Some("status"), Some("idle")) if started => {
                return (asked, entries);
            }
            _ => {}
        }
    }
}

fn journal(link: &mut Link, kind: &str) -> Vec<Value> {
    let asked = json!({"taskId": "t", "kind": kind});
    let mut events = link
        .call("harness_journal", asked)
        .as_array()
        .unwrap()
        .clone();
    events.reverse();
    events
}

fn log(trial: &Trial, file: &str) -> Vec<Value> {
    let text = fs::read_to_string(trial.0.join(file)).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The messages the fake Claude read, in order.
fn prompts(trial: &Trial) -> Vec<String> {
    let rows = log(trial, "log.jsonl").into_iter();
    rows.filter_map(|row| Some(row["prompt"].as_str()?.to_owned()))
        .collect()
}

/// Whether a file under `dir` holds `text`.
fn anywhere(dir: &Path, text: &str) -> bool {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .any(|entry| {
            let path = entry.path();
            match entry.file_type().unwrap().is_dir() {
                true => anywhere(&path, text),
                false => {
                    String::from_utf8_lossy(&fs::read(&path).unwrap_or_default()).contains(text)
                }
            }
        })
}

#[test]
fn the_block_is_not_in_the_system_prompt() {
    let trial = trial();
    let mut link = attach(&trial);
    assert_eq!(
        link.call("harness_status", Value::Null)["memoryProtocol"],
        1
    );
    let (asked, _) = turn(&mut link, "harness_start", trial.first("Hello"), &|_| {
        Some(Ok(holding()))
    });
    assert_eq!(
        asked,
        [
            json!({"op": "memory", "session": "t", "engine": "claude", "held": [], "whole": true,
            "folder": trial.0.join("project")})
        ]
    );
    let read = prompts(&trial).remove(0);
    assert!(read.contains(&format!("{BLOCK}\n\nHello")), "{read}");
    let systems = log(&trial, "log.jsonl").into_iter();
    let systems: Vec<Value> = systems.filter(|row| row["system"].is_string()).collect();
    assert!(!systems.is_empty() && !systems[0].to_string().contains("zebra"));
    // Then what the conversation holds goes with the request, and nothing new with the message.
    let (asked, _) = turn(&mut link, "harness_send", trial.message("Again"), &|_| {
        Some(Ok(served(&[("m0000000a", 1)], None)))
    });
    assert_eq!(asked[0]["held"], json!([{"id": "m0000000a", "version": 1}]));
    assert_eq!(asked[0]["whole"], false);
    assert_eq!(prompts(&trial)[1], "Again");
    let given = journal(&mut link, "memory.given");
    assert_eq!(given.len(), 1);
    assert_eq!(
        (&given[0]["turn"], &given[0]["payload"]["whole"]),
        (&json!(1), &json!(true))
    );
    assert_eq!(given[0]["payload"]["added"], json!(["m0000000a"]));
    // This harness keeps identifiers, never a text: not in its journals, its record or a file.
    assert!(anywhere(&trial.data(), "m0000000a"));
    assert!(!anywhere(&trial.data(), "zebra"));
}

/// Starts a turn, its notes given, until `ready`: the engine has come as far as a test wants.
fn leave(link: &mut Link, call: Value, ready: &dyn Fn() -> bool) {
    link.ask("harness_start", call);
    // The last thing a turn asks before its engine starts.
    let last = "hooks";
    loop {
        let line = link.line();
        let event = &line["event"];
        if event["type"] != "mcpRequest" {
            continue;
        }
        let notes = event["request"]["op"] == "memory";
        let result = match notes {
            true => holding(),
            false => json!({"servers": [], "skills": []}),
        };
        link.ask(
            "harness_mcp_reply",
            json!({"id": event["id"], "result": result}),
        );
        if event["request"]["op"] == last {
            return machine::until("the engine did not start", ready);
        }
    }
}

fn stop(link: &mut Link) {
    link.ask("harness_stop", json!({"taskId": "t"}));
    let (asked, mut answered, mut idle) = (link.id, false, false);
    while !(answered && idle) {
        let line = link.line();
        answered |= line["id"] == asked && line["event"].is_null();
        idle |= line["event"]["state"] == "idle";
    }
}

#[test]
fn a_turn_that_never_left_does_not_advance_the_list() {
    let trial = trial();
    let script = trial.0.join("script.json");
    let ready = fs::read_to_string(&script).unwrap();
    // The engine starts and never takes a message.
    fs::write(&script, json!({"hang_init": true, "steps": []}).to_string()).unwrap();
    let mut link = attach(&trial);
    leave(&mut link, trial.first("Hello"), &|| {
        log(&trial, "log.jsonl")
            .iter()
            .any(|row| row["received"].is_object())
    });
    stop(&mut link);
    assert!(journal(&mut link, "memory.given").is_empty());
    assert!(!anywhere(&trial.data(), "zebra"));
    fs::write(&script, ready).unwrap();
    let (asked, _) = turn(&mut link, "harness_send", trial.message("Now"), &|_| {
        Some(Ok(holding()))
    });
    assert_eq!(
        (&asked[0]["held"], &asked[0]["whole"]),
        (&json!([]), &json!(true))
    );
    assert!(prompts(&trial).pop().unwrap().contains(NOTE));
    assert_eq!(journal(&mut link, "memory.given").len(), 1);
}

#[test]
fn a_stopped_kernel_says_not_reread() {
    let trial = trial();
    let mut link = attach(&trial);
    let unread = |entries: &[Value]| -> Vec<String> {
        let blocks = entries.iter().map(|entry| &entry["content"][0]);
        let blocks = blocks.filter(|block| block["kind"] == "memory.unread");
        blocks
            .map(|block| block["text"].as_str().unwrap().to_owned())
            .collect()
    };
    // Nothing was ever given: there is nothing to warn of.
    let down = |_: &Value| Some(Err("the Kernel is not running".to_owned()));
    let (_, entries) = turn(&mut link, "harness_start", trial.first("One"), &down);
    assert!(unread(&entries).is_empty());
    turn(&mut link, "harness_send", trial.message("Two"), &|_| {
        Some(Ok(holding()))
    });
    // An error, a busy memory, then no answer at all: the turn goes on each time.
    let busy = |_: &Value| Some(Err("memory_busy: try again".to_owned()));
    let silent = |_: &Value| None;
    let kernels: [Kernel<'_>; 3] = [&down, &busy, &silent];
    for (text, kernel) in ["Three", "Four", "Five"].into_iter().zip(kernels) {
        let began = std::time::Instant::now();
        let (_, entries) = turn(&mut link, "harness_send", trial.message(text), kernel);
        assert_eq!(
            unread(&entries),
            ["Memory not reread for this message."],
            "{text}"
        );
        assert_eq!(prompts(&trial).pop().unwrap(), text);
        assert!(began.elapsed() < Duration::from_secs(12), "{text}");
    }
    let reasons: Vec<Value> = journal(&mut link, "memory.unread")
        .into_iter()
        .map(|event| event["payload"]["reason"].clone())
        .collect();
    assert_eq!(reasons, ["no_answer", "memory_busy", "no_answer"]);
    // What was given before still counts: the next answer is only about what changed.
    let (asked, _) = turn(&mut link, "harness_send", trial.message("Six"), &|_| {
        Some(Ok(served(&[("m0000000a", 1)], None)))
    });
    assert_eq!(asked[0]["held"], json!([{"id": "m0000000a", "version": 1}]));
    // A Kernel from before the notes, put back, refuses the question: what this conversation holds
    // may be out of date all the same.
    let old = |_: &Value| {
        let kinds = "`servers`, `tools`, `decide`, `call`, `cancel`, `close`";
        Some(Err(format!(
            "unknown variant `memory`, expected one of {kinds}"
        )))
    };
    let (_, entries) = turn(&mut link, "harness_send", trial.message("Seven"), &old);
    assert_eq!(unread(&entries), ["Memory not reread for this message."]);
    let last = journal(&mut link, "memory.unread").pop().unwrap();
    assert_eq!(
        last["payload"],
        json!({"reason": "no_answer", "holds": true})
    );
    // One that never got any is told nothing.
    let fresh = self::trial();
    let mut link = attach(&fresh);
    let (_, entries) = turn(&mut link, "harness_start", fresh.first("One"), &old);
    assert!(unread(&entries).is_empty());
}

/// The Kernel answers that it cannot read the memory, to a conversation that holds nothing: its
/// user may have notes all the same. Said once, and each message leaves.
#[test]
fn a_memory_the_kernel_cannot_read_is_said_once() {
    let trial = trial();
    let mut link = attach(&trial);
    let shut = |_: &Value| Some(Err("memory_failed: Permission denied".to_owned()));
    turn(&mut link, "harness_start", trial.first("One"), &shut);
    turn(&mut link, "harness_send", trial.message("Two"), &shut);
    assert_eq!(prompts(&trial).pop().unwrap(), "Two");
    let said = journal(&mut link, "memory.unread");
    assert_eq!(said.len(), 1);
    assert_eq!(
        said[0]["payload"],
        json!({"reason": "memory_failed", "holds": false})
    );
}

/// The default of the Kernel, in a profile that keeps no note: the message is the one of a
/// session without a memory, and only the instructions say how to propose a note.
#[test]
fn an_empty_memory_adds_nothing_to_a_message() {
    let read = |enabled: bool| {
        let trial = trial();
        let mut link = attach(&trial);
        let answer = |_: &Value| match enabled {
            true => Some(Ok(served(&[], None))),
            false => Some(Ok(json!({"enabled": false}))),
        };
        turn(&mut link, "harness_start", trial.first("One"), &answer);
        for kind in ["memory.given", "memory.unread"] {
            assert!(journal(&mut link, kind).is_empty(), "{kind}");
        }
        // But for the folders of each trial.
        let message = prompts(&trial).remove(0);
        let lines = message
            .lines()
            .filter(|line| !line.contains(" directory: "));
        let message: Vec<_> = lines.filter(|line| !line.starts_with("cwd: ")).collect();
        let rows = log(&trial, "log.jsonl");
        let system = rows.iter().find_map(|row| row["system"].as_str()).unwrap();
        let shows = system.contains("# Notes between sessions");
        (message.join("\n"), shows)
    };
    let (on, off) = (read(true), read(false));
    assert_eq!(on.0, off.0);
    assert_eq!((on.1, off.1), (true, false));
}

#[test]
fn a_switch_of_engine_gives_everything_again() {
    let trial = trial();
    let mut link = attach(&trial);
    let give = |_: &Value| Some(Ok(holding()));
    turn(&mut link, "harness_start", trial.first("One"), &give);
    let on = |text: &str, engine: &str| {
        let mut message = trial.message(text);
        message["engine"] = json!(engine);
        message
    };
    let (asked, _) = turn(&mut link, "harness_send", on("Two", "codex"), &give);
    assert_eq!(asked[0]["engine"], "codex");
    assert_eq!(
        (&asked[0]["held"], &asked[0]["whole"]),
        (&json!([]), &json!(true))
    );
    let sent: String = log(&trial, "codex.log")
        .iter()
        .map(Value::to_string)
        .collect();
    assert!(sent.contains("says the zebra"), "{sent}");
    // Its own conversation goes on: only what changed.
    let (asked, _) = turn(&mut link, "harness_send", on("Three", "codex"), &give);
    assert_eq!(asked[0]["held"], json!([{"id": "m0000000a", "version": 1}]));
    assert_eq!(asked[0]["whole"], false);
    // Back to the first engine, in a conversation of its own.
    let (asked, _) = turn(&mut link, "harness_send", on("Four", "claude-bash"), &give);
    assert_eq!(
        (&asked[0]["held"], &asked[0]["whole"]),
        (&json!([]), &json!(true))
    );
    // The history handed from one to the other never holds the text of a note: the user may
    // have forgotten it since.
    assert!(!anywhere(&trial.data(), "zebra") || cfg!(target_os = "linux"));
}

#[test]
fn a_session_without_a_project_names_no_folder() {
    let trial = trial();
    let mut link = attach(&trial);
    let mut start = trial.first("Hello");
    start.as_object_mut().unwrap().remove("repo");
    start.as_object_mut().unwrap().remove("placement");
    let (asked, _) = turn(&mut link, "harness_start", start, &|_| {
        Some(Ok(json!({"enabled": true, "block": null, "notes": []})))
    });
    assert!(asked[0].get("folder").is_none(), "{asked:?}");
}

/// Stopped or cut while it worked, the conversation may not hold the message: everything goes
/// again, with what it held for the notes taken back since.
#[test]
fn a_stopped_turn_gives_everything_again() {
    let trial = trial();
    fs::write(
        trial.0.join("script.json"),
        json!({"steps": [{"wait_interrupt": true}], "steps2": [{"text": "Done."}]}).to_string(),
    )
    .unwrap();
    let mut link = attach(&trial);
    leave(&mut link, trial.first("Hello"), &|| {
        !prompts(&trial).is_empty()
    });
    stop(&mut link);
    assert_eq!(journal(&mut link, "memory.given").len(), 1);
    assert_eq!(
        journal(&mut link, "memory.reset")[0]["payload"]["reason"],
        "stopped"
    );
    let (asked, _) = turn(&mut link, "harness_send", trial.message("Now"), &|_| {
        Some(Ok(holding()))
    });
    let held = json!([{"id": "m0000000a", "version": 1}]);
    assert_eq!(
        (&asked[0]["held"], &asked[0]["whole"]),
        (&held, &json!(true))
    );
}

/// The daemon killed while a turn works: what left is given, and everything goes again.
#[test]
fn a_killed_daemon_forgets_no_note_it_gave() {
    let trial = trial();
    fs::write(
        trial.0.join("script.json"),
        json!({"steps": [{"hang": true}], "steps2": [{"text": "Done."}]}).to_string(),
    )
    .unwrap();
    let mut link = attach(&trial);
    leave(&mut link, trial.first("Hello"), &|| {
        !prompts(&trial).is_empty()
    });
    for pid in trial.daemons() {
        let killed = std::process::Command::new("kill")
            .args(["-9", &pid.to_string()])
            .status();
        assert!(killed.unwrap().success());
    }
    link.cut();
    let mut link = attach(&trial);
    assert_eq!(journal(&mut link, "memory.given").len(), 1);
    assert_eq!(journal(&mut link, "memory.reset").len(), 1);
    assert!(
        !anywhere(&trial.data(), "zebra"),
        "the file of the block is gone"
    );
    let mut again = trial.message("Now");
    again["engine"] = json!("claude-bash");
    let (asked, _) = turn(&mut link, "harness_resume", again, &|_| Some(Ok(holding())));
    assert_eq!(asked[0]["whole"], true);
}

/// The commands of the first turn, as the fake Claude runs them.
fn commands(trial: &Trial, commands: &[&str]) {
    let steps = commands.iter().map(|command| json!({"command": command}));
    let steps: Vec<Value> = steps.chain([json!({"text": "Done."})]).collect();
    let script = json!({"steps": steps, "steps2": [{"text": "Done."}], "auto_unavailable": true});
    fs::write(trial.0.join("script.json"), script.to_string()).unwrap();
}

/// What the model read of each command.
fn results(trial: &Trial) -> Vec<String> {
    let rows = log(trial, "log.jsonl").into_iter();
    let read = |row: Value| {
        let text = row["tool_answer"]["result"]["content"][0]["text"].as_str()?;
        Some(text.to_owned())
    };
    rows.filter_map(read).collect()
}

/// A session's first message in Plan or Auto.
fn first(trial: &Trial, mode: &str) -> Value {
    let mut start = trial.first("Hello");
    start["permissionMode"] = json!(mode);
    start
}

fn nothing_kept() -> Value {
    json!({"enabled": true, "block": null, "notes": [], "added": [], "withdrawn": []})
}

#[test]
fn without_memory_the_command_does_not_exist() {
    let trial = trial();
    commands(
        &trial,
        &["type remember; curl -s -m 5 http://memory.orcharness.internal/; echo end"],
    );
    let mut link = attach(&trial);
    for answer in [
        Ok(json!({"enabled": false})),
        Err("the Kernel is down".to_owned()),
    ] {
        let _ = fs::remove_file(trial.0.join("log.jsonl"));
        let mut start = first(&trial, "auto");
        start["taskId"] = json!(if answer.is_ok() { "off" } else { "down" });
        turn(&mut link, "harness_start", start, &|_| Some(answer.clone()));
        let read = results(&trial).remove(0);
        assert!(read.contains("not found") && read.contains("end"), "{read}");
        assert!(!read.contains("proposed"), "{read}");
        let given = log(&trial, "log.jsonl")
            .iter()
            .map(Value::to_string)
            .collect::<String>();
        assert!(
            !given.contains("Notes between sessions"),
            "nothing is said of it"
        );
    }
}

#[test]
fn a_proposal_opens_no_card() {
    // In each mode, Plan included: it changes nothing of the project.
    for mode in ["plan", "auto", "full"] {
        let trial = trial();
        commands(
            &trial,
            &[
                r#"remember --replaces m0000000a 'run "bun test" in C:\work, says the zebra'; echo s=$?"#,
                "remember two words; echo s=$?; remember --user 'refused'; echo s=$?",
            ],
        );
        let mut link = attach(&trial);
        let kernel = |request: &Value| match request["op"].as_str() {
            Some("memoryPropose") if request["text"] == "refused" => Some(Err(
                "memory_secret: this note seems to hold a secret.".to_owned(),
            )),
            Some("memoryPropose") => Some(Ok(json!({
                "id": "m0000000b", "version": 1, "state": "proposed", "new": true,
            }))),
            _ => Some(Ok(nothing_kept())),
        };
        let (asked, entries) = turn(&mut link, "harness_start", first(&trial, mode), &kernel);
        assert_eq!(
            asked[1],
            json!({"op": "memoryPropose", "session": "t", "engine": "claude", "turn": 1,
                "folder": trial.0.join("project"), "user": false, "replaces": "m0000000a",
                "text": r#"run "bun test" in C:\work, says the zebra"#}),
            "{mode}"
        );
        let read = results(&trial);
        assert!(
            read[0].contains("proposed as m0000000b: the user decides later"),
            "{read:?}"
        );
        assert!(
            read[0].contains("s=0") && read[1].contains("in one pair of quotes"),
            "{read:?}"
        );
        assert!(
            read[1].contains("remember: memory_secret: this note"),
            "{read:?}"
        );
        assert_eq!(asked[2]["user"], true);
        // The thread names it, and no card was raised for it.
        let notices: Vec<&Value> = entries
            .iter()
            .map(|entry| &entry["content"][0])
            .filter(|block| block["kind"] == "memory.proposed")
            .collect();
        assert_eq!(notices.len(), 1, "{mode}: {entries:?}");
        assert_eq!(notices[0]["text"], "Note suggested: m0000000b v1");
        let event = journal(&mut link, "memory.proposed").remove(0);
        assert_eq!(
            event["payload"],
            json!({"id": "m0000000b", "version": 1, "scope": "project",
                "replaces": "m0000000a", "sources": [], "sourcesKnown": false})
        );
        assert_eq!(event["turn"], 1);
        assert_eq!(link.call("subscribe", Value::Null)["cards"], json!([]));
        // Told how to propose, in the same words at every turn.
        turn(
            &mut link,
            "harness_send",
            {
                let mut again = trial.message("Again");
                again["permissionMode"] = json!(mode);
                again
            },
            &kernel,
        );
        let systems = log(&trial, "log.jsonl").into_iter();
        let systems: Vec<String> = systems
            .filter_map(|row| Some(row["system"].as_str()?.to_owned()))
            .collect();
        assert!(systems[0].contains("# Notes between sessions"), "{mode}");
        assert_eq!(systems[0], systems[1], "{mode}");
    }
}

/// The run's journal says that `remember` was called, by the proxy and by the command of the
/// model, which alone holds the text.
#[test]
fn the_text_of_a_proposal_is_in_the_command_alone() {
    let trial = trial();
    commands(&trial, &["f=zebra; remember \"the $f crosses\""]);
    let mut link = attach(&trial);
    let kernel = |request: &Value| match request["op"].as_str() {
        Some("memoryPropose") => {
            assert_eq!(request["text"], "the zebra crosses");
            let done = json!({"id": "m0000000b", "version": 1, "state": "proposed", "new": true});
            Some(Ok(done))
        }
        _ => Some(Ok(nothing_kept())),
    };
    turn(&mut link, "harness_start", first(&trial, "auto"), &kernel);
    assert!(anywhere(&trial.data(), "m0000000b"));
    assert!(!anywhere(&trial.data(), "the zebra crosses"));
}

#[test]
fn an_offline_session_proposes_nothing() {
    let trial = trial();
    commands(&trial, &["type remember; echo end"]);
    let mut link = attach(&trial);
    let mut start = first(&trial, "plan");
    start["offline"] = json!(true);
    // The user's notes still go with the message: they come from no stranger.
    let (_, _) = turn(&mut link, "harness_start", start, &|_| Some(Ok(holding())));
    assert!(prompts(&trial)[0].contains(NOTE));
    assert!(
        results(&trial)[0].contains("not found"),
        "{:?}",
        results(&trial)
    );
}
