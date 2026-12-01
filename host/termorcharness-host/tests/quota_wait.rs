//! `quota.wait` from the outside: `termorcharnessd` on a data directory of its own, reached on
//! its socket as a window reaches it, with the scripted Codex app-server standing in for
//! Codex on an instance that is not the default one. Its `refuse` file makes one turn
//! refused for a used-up window whose reset time (two seconds ahead) comes in the
//! structured `account/rateLimits/updated`; the wake comes after it and the grace, on the
//! real monotonic clock. No model runs.
#![cfg(unix)]

use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use termorcharness_host::daemon::local::{self, Connection};
use termorcharness_host::quota_wait::RESET_GRACE;
use termorcharness_store::journal::{Event, Journal};

const TERMORCHARNESSD: &str = env!("CARGO_BIN_EXE_termorcharnessd");
const FAKE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/daemon_codex.py"
);
const WAIT: Duration = Duration::from_secs(60);

fn ready() -> Option<PathBuf> {
    termorcharness_sandbox::testing::backend_or_skip()?;
    let python = termorcharness_kernel::find_python();
    if python.is_none() {
        termorcharness_sandbox::testing::skip(
            "l’agent scripté est un script Python 3, introuvable ici",
        );
    }
    python
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A machine with `quota.wait` on, a second Codex instance, and the scripted Codex.
struct Machine {
    _dir: tempfile::TempDir,
    data: PathBuf,
    folder: PathBuf,
    agent: PathBuf,
    log: PathBuf,
    quota: PathBuf,
}

fn machine(python: &Path) -> Machine {
    use termorcharness_core::flags::{write_file, Flag};
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    write_file(&data, Flag::PythonEnv, Some(false)).unwrap();
    write_file(&data, Flag::EngineSandbox, Some(false)).unwrap();
    write_file(&data, Flag::QuotaWait, Some(true)).unwrap();
    let folder = dir.path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("a.txt"), "a\n").unwrap();
    let quota = dir.path().join("quota");
    std::fs::create_dir_all(&quota).unwrap();
    let log = dir.path().join("codex.log");
    let script = dir.path().join("codex");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\nexec '{}' '{FAKE}' FAKE_VERSION={} FAKE_TURN=quota 'FAKE_QUOTA_DIR={}' 'FAKE_LOG={}' \"$@\"\n",
            python.display(),
            termorcharness_engine_codex::CODEX_VERSION,
            quota.display(),
            log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
    Machine {
        _dir: dir,
        data,
        folder,
        agent: script,
        log,
        quota,
    }
}

impl Machine {
    fn spawn(&self) -> Daemon {
        let child = Command::new(TERMORCHARNESSD)
            .arg("--data")
            .arg(&self.data)
            .env("TERMORCHARNESS_CODEX", &self.agent)
            .stdin(Stdio::null())
            .spawn()
            .unwrap();
        until("termorcharnessd n’a pas ouvert son socket", || {
            local::socket(&self.data).exists()
        });
        Daemon(child)
    }

    fn window(&self) -> Connection {
        let stream = local::reach(Path::new(TERMORCHARNESSD), &self.data).unwrap();
        Connection::open(stream, |_| {}, || {}).unwrap()
    }

    /// The next turn is refused for its quota (`settings`: see the fixture).
    fn refuse_next(&self, settings: Value) {
        std::fs::write(self.quota.join("refuse"), settings.to_string()).unwrap();
    }

    /// A second Codex instance, added as a window adds one: never the default.
    fn instance(&self, window: &Connection) -> String {
        let added = window
            .call(
                "harness_provider_instance_add",
                json!({ "driver": "codex", "label": "Travail B", "auth": "subscription" }),
            )
            .unwrap();
        let id = added["id"]
            .as_str()
            .unwrap_or_else(|| panic!("{added}"))
            .to_owned();
        assert_ne!(id, "codex");
        id
    }

    fn start(&self, window: &Connection, task: &str, consigne: &str) -> String {
        let instance = self.instance(window);
        window
            .call(
                "harness_start",
                json!({
                    "taskId": task, "repo": self.folder, "engine": "codex", "instance": instance,
                    "placement": "folder", "permissionMode": "auto",
                    "consigne": consigne, "attachments": [],
                }),
            )
            .unwrap();
        instance
    }

    fn events(&self, task: &str) -> Vec<Event> {
        Journal::open_query_only(self.data.join("journal.sqlite3"))
            .and_then(|j| j.task_events(task))
            .unwrap_or_default()
    }

    fn decisions(&self, task: &str) -> Vec<String> {
        self.events(task)
            .into_iter()
            .filter(|e| e.kind == "task.quota_wait")
            .map(|e| {
                e.payload["decision"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }

    /// The prompts the scripted Codex received, in order.
    fn prompts(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry["received"]["method"] == "turn/start")
            .map(|entry| {
                entry["received"]["params"]["input"][0]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect()
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn position(all: &[Event], what: &str, found: impl Fn(&Event) -> bool) -> usize {
    all.iter()
        .position(found)
        .unwrap_or_else(|| panic!("{what} absent du journal"))
}

fn waits(decision: &'static str) -> impl Fn(&Event) -> bool {
    move |e: &Event| e.kind == "task.quota_wait" && e.payload["decision"] == decision
}

/// Longer than the reset (two seconds ahead) plus the grace: a wake would have come.
fn past_the_wake() -> Duration {
    Duration::from_secs(3) + RESET_GRACE + Duration::from_secs(2)
}

fn parked(m: &Machine, window: &Connection, task: &str) {
    until("la demande n’a pas été mise en attente", || {
        m.decisions(task).iter().any(|d| d == "wait")
    });
    let snapshot = window.call("subscribe", Value::Null).unwrap();
    let view = snapshot["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["taskId"] == task)
        .cloned()
        .unwrap();
    assert_eq!(view["state"], "idle", "{view}");
    assert!(
        view["error"]
            .as_str()
            .is_some_and(|e| e.starts_with("En attente de quota jusqu")),
        "{view}"
    );
}

#[test]
fn a_refused_request_waits_then_goes_again_on_its_instance_with_the_same_prompt() {
    let Some(python) = ready() else { return };
    let m = machine(&python);
    let _daemon = m.spawn();
    let window = m.window();
    let task = "desk-quota-wait-1";
    m.refuse_next(json!({}));
    let instance = m.start(&window, task, "Écris le rapport.");
    parked(&m, &window, task);
    until("le tour réveillé ne s’est pas terminé", || {
        m.events(task).iter().any(|e| e.kind == "turn.finished")
    });
    let prompts = m.prompts();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    assert_eq!(
        prompts[0], prompts[1],
        "the same request, as the user wrote it"
    );
    assert!(prompts[1].contains("Écris le rapport."), "{prompts:?}");

    let all = m.events(task);
    let failed = position(&all, "turn.failed", |e| e.kind == "turn.failed");
    assert!(all[failed].payload["refusal"]["resetsAtMs"].is_i64());
    let wait = position(&all, "wait", waits("wait"));
    let wake = position(&all, "resume", waits("resume"));
    let started = position(&all, "turn.started du réveil", |e| {
        e.kind == "turn.started" && e.seq > all[wake].seq
    });
    let finished = position(&all, "turn.finished", |e| e.kind == "turn.finished");
    assert!(failed < wait && wait < wake && wake < started && started < finished);
    assert_eq!(all[wake].payload["wake"], 1);
    assert_eq!(all[wake].payload["originSeq"], all[failed].seq);
    let created = position(&all, "task.created", |e| e.kind == "task.created");
    assert_eq!(all[created].payload["instance"], instance.as_str());
    assert!(
        !all.iter().any(|e| e.kind == "task.engine_changed"),
        "never another instance"
    );
}

#[test]
fn a_message_replaces_the_waiting_request_and_only_it_wakes() {
    let Some(python) = ready() else { return };
    let m = machine(&python);
    let _daemon = m.spawn();
    let window = m.window();
    let task = "desk-quota-wait-2";
    m.refuse_next(json!({}));
    m.start(&window, task, "Ancienne consigne.");
    parked(&m, &window, task);
    // The user sends another request, refused in turn: it waits, as its own.
    m.refuse_next(json!({}));
    window
        .call(
            "harness_send",
            json!({ "taskId": task, "consigne": "Nouvelle consigne.", "attachments": [] }),
        )
        .unwrap();
    until("le tour réveillé ne s’est pas terminé", || {
        m.events(task).iter().any(|e| e.kind == "turn.finished")
    });
    let prompts = m.prompts();
    assert_eq!(prompts.len(), 3, "{prompts:?}");
    assert!(prompts[0].contains("Ancienne consigne."), "{prompts:?}");
    assert!(prompts[1].contains("Nouvelle consigne."), "{prompts:?}");
    assert_eq!(prompts[2], prompts[1], "only the new request wakes");
    assert_eq!(m.decisions(task), ["wait", "replaced", "wait", "resume"]);
}

#[test]
fn a_turn_that_acted_or_a_time_in_an_error_s_words_does_not_wait() {
    let Some(python) = ready() else { return };
    let m = machine(&python);
    let _daemon = m.spawn();
    let window = m.window();
    // A cell ran before the refusal: only the reset time is said.
    m.refuse_next(json!({ "act": true }));
    m.start(&window, "desk-quota-acted", "Agis.");
    until("aucune décision pour le tour qui a agi", || {
        !m.decisions("desk-quota-acted").is_empty()
    });
    assert_eq!(m.decisions("desk-quota-acted"), ["no_wake"]);
    let acted = m.events("desk-quota-acted");
    assert!(
        acted.iter().any(|e| e.kind == "tool.requested"),
        "a cell ran"
    );
    let refused = acted.iter().find(|e| e.kind == "turn.failed").unwrap();
    assert!(refused.payload["refusal"]["resetsAtMs"].is_i64());
    // A time in the error's words only: no reset time, no decision at all.
    m.refuse_next(json!({ "snapshot": false,
        "message": "You've hit your usage limit · resets at 14:05 (1800000060)" }));
    m.start(&window, "desk-quota-words", "Lis.");
    until("le tour refusé", || {
        m.events("desk-quota-words")
            .iter()
            .any(|e| e.kind == "turn.failed")
    });
    std::thread::sleep(past_the_wake());
    let failed = m
        .events("desk-quota-words")
        .into_iter()
        .find(|e| e.kind == "turn.failed")
        .unwrap();
    assert_eq!(failed.payload["refusal"]["kind"], "quota");
    assert!(failed.payload["refusal"]["resetsAtMs"].is_null());
    assert!(m.decisions("desk-quota-words").is_empty());
    assert_eq!(m.decisions("desk-quota-acted"), ["no_wake"]);
    assert_eq!(m.prompts().len(), 2, "nothing sent again");
}

#[test]
fn an_interruption_cancels_the_wait() {
    let Some(python) = ready() else { return };
    let m = machine(&python);
    let _daemon = m.spawn();
    let window = m.window();
    let task = "desk-quota-cancel";
    m.refuse_next(json!({}));
    m.start(&window, task, "Attends.");
    parked(&m, &window, task);
    let interrupted = window
        .call("harness_interrupt", json!({ "taskId": task }))
        .unwrap();
    assert_eq!(interrupted, json!(true));
    std::thread::sleep(past_the_wake());
    assert_eq!(m.decisions(task), ["wait", "cancelled"]);
    assert_eq!(m.prompts().len(), 1, "no wake after the cancel");
}

#[test]
fn a_restart_of_the_daemon_abandons_the_wait() {
    let Some(python) = ready() else { return };
    let m = machine(&python);
    let task = "desk-quota-restart";
    {
        let _daemon = m.spawn();
        let window = m.window();
        m.refuse_next(json!({}));
        m.start(&window, task, "Attends.");
        parked(&m, &window, task);
        // Killed while the request waits.
    }
    // The killed daemon left its socket: the next one replaces it.
    let _ = std::fs::remove_file(local::socket(&m.data));
    let _daemon = m.spawn();
    until("l’attente n’a pas été abandonnée", || {
        m.decisions(task).iter().any(|d| d == "abandoned")
    });
    std::thread::sleep(past_the_wake());
    assert_eq!(m.decisions(task), ["wait", "abandoned"]);
    assert_eq!(m.prompts().len(), 1, "never woken after the restart");
}
