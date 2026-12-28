//! A goal set or resumed on a closed session reopens it as a message does, starts one turn,
//! and survives a daemon killed at once (SIGKILL) at any point: never a goal left running
//! with no turn, never two turns for one request. The scripted Codex (`daemon_codex.py`)
//! stands in for the real one, so no model runs.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
mod closed_session;
use closed_session::{settle, Daemon, Setup, TASK};
use serde_json::{json, Value};
use std::path::PathBuf;

const OBJECTIVE: &str = "Make the night build pass on every platform";

impl Daemon {
    fn set(&self, key: &str, objective: &str) -> Result<Value, String> {
        self.call(
            "harness_goal_set",
            json!({
                "taskId": TASK, "objective": objective, "idempotencyKey": key,
                "limits": { "continuations": 3 },
            }),
        )
    }

    fn resume(&self, key: &str) -> Result<Value, String> {
        self.call(
            "harness_goal_control",
            json!({ "taskId": TASK, "action": "resume", "idempotencyKey": key }),
        )
    }

    fn goal(&self) -> Value {
        self.call("harness_goal_get", json!({ "taskId": TASK }))
            .unwrap()
    }
}

#[test]
fn a_closed_session_takes_a_goal_and_starts_one_turn_on_what_it_was() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    let set = daemon.set("k1", OBJECTIVE).unwrap();
    assert_eq!(
        (&set["status"], &set["objective"]),
        (&json!("active"), &json!(OBJECTIVE))
    );
    setup.until_turns(2);
    // The answer was lost: the same request again, then its key on another one.
    assert_eq!(daemon.set("k1", OBJECTIVE).unwrap()["id"], set["id"]);
    let reused = daemon.set("k1", "Something else").unwrap_err();
    assert!(reused.contains("already used"), "{reused}");
    let second = daemon.set("k2", OBJECTIVE).unwrap_err();
    assert!(second.contains("already in progress"), "{second}");
    settle();
    assert_eq!(daemon.count("goal.created"), 1);
    assert_eq!(daemon.count("turn.started"), 2);
    let turns = setup.turns();
    assert_eq!(turns.len(), 2);
    assert!(turns[1].to_string().contains(OBJECTIVE));
    // Its folder, model, effort and rights are those of the message before it.
    for field in ["cwd", "model", "effort", "approvalPolicy", "sandboxPolicy"] {
        assert_eq!(turns[0][field], turns[1][field], "{field}");
    }
    assert_eq!(
        (&turns[1]["model"], &turns[1]["effort"]),
        (&json!("gpt-test"), &json!("low"))
    );
    assert_eq!(daemon.count("task.mode_changed"), 0);
    assert_eq!(daemon.count("task.engine_changed"), 0);
}

#[test]
fn a_daemon_killed_before_the_turn_leaves_a_goal_to_start_once() {
    let Some(setup) = Setup::new() else { return };
    drop(Daemon::with_a_closed_session(&setup));
    // A relaunch: no session is open. The engine does not start before the daemon dies.
    let daemon = Daemon::open(&setup);
    setup.mark("hold_start", true);
    let set = daemon.set("k1", OBJECTIVE).unwrap();
    assert_eq!(set["status"], "active");
    daemon.until("goal.created", 1);
    drop(daemon);
    setup.mark("hold_start", false);

    let daemon = Daemon::open(&setup);
    let cut = daemon.goal();
    assert_eq!(
        (&cut["id"], &cut["status"], &cut["reason"]),
        (
            &set["id"],
            &json!("paused"),
            &json!("session closed: resume to continue")
        ),
        "nothing runs: it says so"
    );
    settle();
    assert_eq!(setup.turns().len(), 1, "nothing starts by itself");
    assert_eq!(daemon.set("k1", OBJECTIVE).unwrap()["id"], set["id"]);
    setup.until_turns(2);
    daemon.set("k1", OBJECTIVE).unwrap();
    settle();
    assert_eq!(daemon.count("goal.created"), 1);
    assert_eq!(daemon.count("turn.started"), 2);
    assert_eq!(setup.turns().len(), 2);
}

#[test]
fn a_goal_resumes_after_a_relaunch_once_per_request() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    daemon.set("k1", OBJECTIVE).unwrap();
    setup.until_turns(2);
    drop(daemon);

    let daemon = Daemon::open(&setup);
    assert_eq!(daemon.goal()["status"], "paused");
    // Only the time at work counts, not the wait.
    let worked = daemon.goal()["elapsedSeconds"].as_u64().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2_500));
    assert_eq!(daemon.goal()["elapsedSeconds"], worked);
    // The request that set it is over: sent again, it neither sets nor resumes anything.
    assert_eq!(daemon.set("k1", OBJECTIVE).unwrap()["status"], "paused");
    settle();
    assert_eq!(setup.turns().len(), 2);
    assert_eq!(daemon.resume("r1").unwrap()["status"], "active");
    setup.until_turns(3);
    assert_eq!(daemon.resume("r1").unwrap()["status"], "active");
    settle();
    assert_eq!(setup.turns().len(), 3);
    let resumed = daemon.events("goal.status");
    let resumed = resumed.iter().filter(|e| e["payload"]["resumed"] == true);
    assert_eq!(resumed.count(), 1);

    // Paused since by the user: the old request does not undo it.
    let pause = json!({ "taskId": TASK, "action": "pause" });
    daemon.call("harness_goal_control", pause).unwrap();
    assert_eq!(daemon.resume("r1").unwrap()["status"], "paused");
}

/// `/goal resume` as a message, what a client older than `goalProtocol: 2` sends.
#[test]
fn a_message_still_resumes_a_goal_on_a_closed_session() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    daemon.set("k1", OBJECTIVE).unwrap();
    setup.until_turns(2);
    drop(daemon);
    let daemon = Daemon::open(&setup);
    daemon.say("/goal resume");
    setup.until_turns(3);
    settle();
    assert_eq!(setup.turns().len(), 3);
    assert_eq!(daemon.goal()["status"], "active");
}

#[test]
fn a_released_copy_is_made_again_for_the_goal() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    let created = &daemon.events("task.created")[0];
    let copy = PathBuf::from(created["payload"]["worktree"].as_str().unwrap());
    assert!(copy.join("notes.txt").exists() && copy != setup.project);
    let task = json!({ "taskId": TASK });
    let shown = daemon
        .call("harness_worktree_release_preview", task)
        .unwrap();
    let release = json!({ "taskId": TASK, "previewToken": shown["previewToken"] });
    let released = daemon.call("harness_worktree_release", release).unwrap();
    assert_eq!(released["outcome"], "released", "{released}");
    assert!(!copy.exists());

    daemon.set("k1", OBJECTIVE).unwrap();
    setup.until_turns(2);
    assert!(copy.join("notes.txt").exists(), "at the same place");
    assert_eq!(setup.turns()[0]["cwd"], setup.turns()[1]["cwd"]);
    assert_eq!(daemon.count("turn.started"), 2);
}

#[test]
fn an_engine_that_does_not_start_pauses_the_goal_with_the_reason() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    setup.mark("broken", true);
    daemon.set("k1", OBJECTIVE).unwrap();
    daemon.until("goal.status", 1);
    let goal = daemon.goal();
    assert_eq!(goal["status"], "paused");
    let reason = goal["reason"].as_str().unwrap();
    assert!(reason.starts_with("the turn could not start"), "{reason}");
    assert_eq!(daemon.count("turn.started"), 1);
    // Sent again, the request changes nothing: only the user's resume tries again.
    assert_eq!(daemon.set("k1", OBJECTIVE).unwrap()["status"], "paused");
    settle();
    assert_eq!(daemon.count("turn.started"), 1);
    setup.mark("broken", false);
    daemon.resume("r1").unwrap();
    setup.until_turns(2);
    assert_eq!(daemon.count("goal.created"), 1);
}

#[test]
fn an_unknown_or_deleted_task_is_refused_by_its_name() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    let delete = json!({ "taskId": TASK });
    daemon.call("harness_delete", delete).unwrap();
    for task in [TASK, "desk-never-existed-anywhere"] {
        let set = json!({ "taskId": task, "objective": OBJECTIVE });
        let resume = json!({ "taskId": task, "action": "resume" });
        for refused in [
            daemon.call("harness_goal_set", set).unwrap_err(),
            daemon.call("harness_goal_control", resume).unwrap_err(),
        ] {
            assert!(refused.contains(task), "{refused}");
            assert!(refused.contains("missing from the journal"), "{refused}");
        }
    }
    settle();
    assert_eq!(setup.turns().len(), 1);
}

/// A message the stop left in the queue is the user's too: it goes first, then the goal, each
/// once.
#[test]
fn a_message_left_in_the_queue_goes_before_the_goal() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_closed_session(&setup);
    // Admitted, and the daemon dies before its turn: the engine does not answer yet.
    setup.mark("hold_start", true);
    let message = json!({
        "taskId": TASK, "consigne": "Left behind", "attachments": [], "model": null,
        "effort": null, "fast": null, "idempotencyKey": "m1",
    });
    daemon.call("harness_resume", message).unwrap();
    daemon.until("turn.queued_by_user", 1);
    drop(daemon);
    setup.mark("hold_start", false);
    assert_eq!(setup.turns().len(), 1);

    let daemon = Daemon::open(&setup);
    daemon.set("k1", OBJECTIVE).unwrap();
    setup.until_turns(2);
    settle();
    let turns = setup.turns();
    assert_eq!(turns.len(), 2, "the goal waits for the end of that turn");
    assert!(turns[1].to_string().contains("Left behind"));
    setup.mark("release", true);
    setup.until_turns(3);
    let turns = setup.turns();
    assert!(turns[2].to_string().contains(OBJECTIVE));
    let left = turns
        .iter()
        .filter(|t| t.to_string().contains("Left behind"));
    assert_eq!(left.count(), 1);
    let first = daemon.events("goal.continued");
    let first = first.iter().filter(|e| e["payload"]["reason"] == "started");
    assert_eq!(first.count(), 1, "one departure");
}
