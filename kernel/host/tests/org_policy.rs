//! The rules of an organization on the built daemon, whose engine is a scripted Codex. Its file
//! is one of the test: only a build with the feature `policy-fixture` reads another place than
//! the administrator's, and `a_build_for_the_user_ignores_the_variable` runs in the others.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
mod closed_session;
#[cfg(feature = "policy-fixture")]
use closed_session::{settle, TASK};
use closed_session::{Daemon, Setup};
use serde_json::json;
#[cfg(feature = "policy-fixture")]
use serde_json::Value;
use std::path::PathBuf;

const VARIABLE: &str = "ORCHARNESS_POLICY_FIXTURE";
const CODEX: &str = r#"{"schema": 1, "organization": "Example", "engines": ["codex"]}"#;
#[cfg(feature = "policy-fixture")]
const CLAUDE: &str = r#"{"schema": 1, "organization": "Example", "engines": ["claude"]}"#;

fn rules(setup: &Setup, text: &str) -> PathBuf {
    let folder = setup.dir.path().join("rules");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.canonicalize().unwrap().join("policy.json");
    std::fs::write(&path, text).unwrap();
    // Rules somebody else may write are no rules, and the umask of a group gives them that right.
    for (at, mode) in [(&folder, 0o700), (&path, 0o600)] {
        let mode = std::os::unix::fs::PermissionsExt::from_mode(mode);
        std::fs::set_permissions(at, mode).unwrap();
    }
    path
}

#[cfg(feature = "policy-fixture")]
fn open(setup: &Setup, text: &str) -> Daemon {
    let path = rules(setup, text);
    Daemon::open_with(setup, &[(VARIABLE, &path)])
}

#[cfg(feature = "policy-fixture")]
fn start(setup: &Setup, mode: &str) -> Value {
    json!({
        "taskId": TASK, "repo": setup.project, "engine": "codex", "placement": "folder",
        "permissionMode": mode, "system": null, "systemDigest": null,
        "consigne": "Read the notes", "attachments": [], "model": "gpt-test",
        "effort": "low", "fast": null, "idempotencyKey": "night/1",
    })
}

/// A program a user could download reads no place but the administrator's.
#[cfg(not(feature = "policy-fixture"))]
#[test]
fn a_build_for_the_user_ignores_the_variable() {
    let Some(setup) = Setup::new() else { return };
    let path = rules(&setup, CODEX);
    let daemon = Daemon::open_with(&setup, &[(VARIABLE, &path)]);
    let status = daemon.call("harness_status", json!({})).unwrap();
    let view = daemon.call("harness_policy", json!({})).unwrap();
    // This machine may have real rules: those of the test are not them.
    assert_ne!(view["organization"], "Example");
    assert_eq!(status["policyDigest"], view["digest"]);
}

#[cfg(feature = "policy-fixture")]
mod ruled {
    use super::*;

    #[track_caller]
    fn refused(answer: Result<Value, String>, key: &str, value: &str) {
        let error = answer.unwrap_err();
        let expected = format!("policy:{key}: ");
        assert!(
            error.contains(&expected) && error.contains(value),
            "{error}"
        );
    }

    fn admitted(daemon: &Daemon) -> Value {
        let key = json!({ "idempotencyKey": "night/1" });
        daemon.call("harness_start_admission", key).unwrap()["admitted"].clone()
    }

    fn log(daemon: &Daemon) -> Vec<Value> {
        let page = daemon.call("harness_audit", json!({})).unwrap();
        let lines = page["lines"].as_array().unwrap().iter();
        lines
            .map(|line| serde_json::from_str(line.as_str().unwrap()).unwrap())
            .collect()
    }

    /// AC-105.2 and AC-105.10: refused, then the same key once the rules allow it.
    #[test]
    fn a_refused_start_frees_its_key() {
        let Some(setup) = Setup::new() else { return };
        setup.mark("release", true);
        let daemon = open(&setup, CLAUDE);
        refused(
            daemon.call("harness_start", start(&setup, "auto")),
            "engines",
            "codex",
        );
        assert_eq!(admitted(&daemon), false);
        assert_eq!(daemon.count("task.created"), 0);
        // The file changes: this daemon says to restart, and still takes no key.
        rules(&setup, CODEX);
        refused(
            daemon.call("harness_start", start(&setup, "auto")),
            "changed",
            "Restart",
        );
        assert_eq!(admitted(&daemon), false);
        daemon.quit();
        settle();
        assert!(setup.turns().is_empty(), "Codex was asked");

        let daemon = open(&setup, CODEX);
        daemon.call("harness_start", start(&setup, "auto")).unwrap();
        daemon.until("turn.finished", 1);
        assert_eq!(admitted(&daemon), true);
        assert_eq!(setup.turns().len(), 1);
    }

    /// Neither its account nor its models are asked of an engine the rules leave out: its program
    /// does not start. One they allow is asked.
    #[test]
    fn a_forbidden_engine_is_not_started_to_be_read() {
        use std::os::unix::fs::PermissionsExt as _;
        for (text, allowed) in [(CLAUDE, false), (CODEX, true)] {
            let Some(setup) = Setup::new() else { return };
            let (codex, real) = (
                setup.dir.path().join("codex"),
                setup.dir.path().join("codex-real"),
            );
            let starts = setup.dir.path().join("starts");
            std::fs::rename(&codex, &real).unwrap();
            // Every start but the reading of its version, which a daemon does as it opens.
            let marked = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] || echo \"$*\" >>'{}'\nexec '{}' \"$@\"\n",
                starts.display(),
                real.display()
            );
            std::fs::write(&codex, marked).unwrap();
            std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
            let daemon = open(&setup, text);
            let account = daemon.call("harness_account", json!({ "provider": "chatgpt" }));
            let models = daemon.call("harness_models", json!({ "engine": "codex" }));
            settle();
            assert_eq!(starts.exists(), allowed, "{account:?} {models:?}");
            if !allowed {
                refused(account, "engines", "codex");
                refused(models, "engines", "codex");
                continue;
            }
            // Left out while the daemon runs, then rules nobody can read: those it opened with no
            // longer say anything.
            std::fs::remove_file(&starts).unwrap();
            for text in [CLAUDE, "{"] {
                rules(&setup, text);
                let account = daemon.call("harness_account", json!({ "provider": "chatgpt" }));
                refused(account, "changed", "Restart");
                let models = daemon.call("harness_models", json!({ "engine": "codex" }));
                refused(models, "changed", "Restart");
            }
            settle();
            assert!(!starts.exists(), "it was started under other rules");
        }
        // Read when it opens, and of no use: no engine is asked.
        let Some(setup) = Setup::new() else { return };
        let daemon = open(&setup, "{");
        let account = daemon.call("harness_account", json!({ "provider": "chatgpt" }));
        refused(account, "invalid", "administrator");
    }

    /// Before a worktree exists, a refusal is in the log with who asked.
    #[test]
    fn a_refused_start_is_in_the_log() {
        let Some(setup) = Setup::new() else { return };
        let text = CLAUDE.replace("}", r#", "audit": {}}"#);
        let daemon = open(&setup, &text);
        let mut asked = start(&setup, "auto");
        asked["actor"] = json!("device");
        refused(daemon.call("harness_start", asked), "engines", "codex");
        let line = log(&daemon).pop().unwrap();
        assert_eq!(line["event"], "turn.refused");
        assert_eq!(line["actor"], "device");
        let expected = json!({"engine": "codex", "connection": "account", "mode": "auto",
            "key": "engines"});
        assert_eq!(line["detail"], expected);
    }

    /// A message to a session that is open, closed, or asked to change engine.
    #[test]
    fn a_refused_message_leaves_the_session_as_it_was() {
        let Some(setup) = Setup::new() else { return };
        setup.mark("release", true);
        let daemon = open(&setup, CODEX);
        daemon.call("harness_start", start(&setup, "auto")).unwrap();
        daemon.until("turn.finished", 1);
        let message = |more: Value| {
            let mut message = json!({
                "taskId": TASK, "consigne": "Again", "attachments": [], "model": null,
                "effort": null, "fast": null, "idempotencyKey": "again/1",
            });
            let fields = message.as_object_mut().unwrap();
            fields.extend(more.as_object().unwrap().clone());
            message
        };
        let claude = message(json!({ "engine": "claude" }));
        refused(daemon.call("harness_send", claude), "engines", "claude");
        assert_eq!(daemon.count("task.engine_changed"), 0);
        // The same key is still free for a message the rules allow.
        daemon.call("harness_send", message(json!({}))).unwrap();
        daemon.until("turn.finished", 2);
        let side = json!({
            "taskId": TASK, "question": "Why?", "engine": "claude", "model": null, "effort": null
        });
        let _ = daemon.call("harness_side_question", side).unwrap_err();
        let rewrite = json!({ "engine": "claude", "text": "Helo", "action": "correct" });
        let _ = daemon.call("harness_rewrite_text", rewrite).unwrap_err();
        daemon.close();
        daemon.quit();

        // Closed, under rules that no longer allow its engine.
        let daemon = open(&setup, CLAUDE);
        let resume = message(json!({ "idempotencyKey": "later/1" }));
        refused(
            daemon.call("harness_resume", resume.clone()),
            "engines",
            "codex",
        );
        assert_eq!(daemon.count("task.reopened"), 0);
        assert!(!daemon.events("turn.finished").is_empty(), "still readable");
        daemon.quit();
        let daemon = open(&setup, CODEX);
        daemon.call("harness_resume", resume).unwrap();
        daemon.until("turn.finished", 3);
        assert_eq!(setup.turns().len(), 3);
    }

    /// `maxMode` on the command line of a client: the mode, then what is missing of the sandbox,
    /// which the scripted engine of these tests runs without.
    #[test]
    fn full_access_and_a_sandbox_turned_off_are_refused() {
        let Some(setup) = Setup::new() else { return };
        let auto = r#"{"schema": 1, "organization": "Example", "maxMode": "auto"}"#;
        let daemon = open(&setup, auto);
        for (mode, value) in [
            ("full", "full"),
            ("auto", "engine.sandbox=off"),
            ("plan", "engine.sandbox=off"),
        ] {
            refused(
                daemon.call("harness_start", start(&setup, mode)),
                "maxMode",
                value,
            );
        }
        settle();
        assert!(setup.turns().is_empty());
    }

    /// AC-105.9 on the built daemon: a log that cannot be written closes the turn, with its key.
    #[test]
    fn the_log_names_who_asked_and_closes_the_turns_it_cannot_take() {
        use std::os::unix::fs::PermissionsExt;
        let Some(setup) = Setup::new() else { return };
        setup.mark("release", true);
        let audited = r#"{"schema": 1, "organization": "Example", "audit": {}}"#;
        let daemon = open(&setup, audited);
        // Answered once the harness is open, and its log with it.
        let view = daemon.call("harness_policy", json!({})).unwrap();
        assert_eq!(view["audit"]["state"], "open");
        let folder = setup.data.join("audit");
        let set = |mode| {
            let mode = std::fs::Permissions::from_mode(mode);
            std::fs::set_permissions(&folder, mode).unwrap();
        };
        set(0o777);
        let mut asked = start(&setup, "auto");
        asked["actor"] = json!("schedule");
        let answer = daemon.call("harness_start", asked.clone());
        refused(answer, "audit", "cannot be written");
        assert_eq!(admitted(&daemon), false);
        set(0o700);
        daemon.call("harness_start", asked).unwrap();
        daemon.until("turn.finished", 1);
        let of = |event: &str| -> Vec<Value> {
            let mut lines = log(&daemon);
            lines.retain(|line| line["event"] == event);
            lines
        };
        for event in [
            "turn.requested",
            "session.created",
            "turn.started",
            "turn.finished",
        ] {
            let lines = of(event);
            assert_eq!(lines.len(), 1, "{event}");
            assert_eq!(lines[0]["actor"], "schedule", "{event}");
            assert_eq!(lines[0]["session"], TASK);
        }
        let started = of("turn.started").remove(0);
        assert_eq!(started["project"], "project");
        assert_eq!(
            started["detail"],
            json!({"engine": "codex", "connection": "account", "mode": "auto"})
        );
        // Another client writes at the same time: one chain all the same.
        let message = json!({
            "taskId": TASK, "consigne": "Again", "attachments": [], "model": null,
            "effort": null, "fast": null, "actor": "device",
        });
        daemon.call("harness_send", message).unwrap();
        daemon.until("turn.finished", 2);
        assert_eq!(of("turn.started")[1]["actor"], "device");
        orcharness_kernel_core::audit::verify(&folder, None).unwrap();
    }
}
