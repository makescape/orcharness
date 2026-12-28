//! What the operator decides after the app was relaunched: a proposed plan, a question of the
//! engine. The decision reopens the session as a message does, is journaled before the turn it
//! starts, and starts it once, whatever stops the daemon (SIGKILL) or its engine. A permission
//! is never granted this way.
// The local daemon refuses to start when the server feature enables the SSH host backend.
#![cfg(all(unix, not(feature = "server")))]
mod closed_session;
use closed_session::{settle, until, Daemon, Setup, TASK};
use serde_json::{json, Value};
use std::path::PathBuf;

const PLAN: &str = "Write bonjour to hello.txt.";

impl Daemon {
    /// A session in Plan whose turn proposed a plan; its id.
    fn with_a_plan(setup: &Setup) -> (Self, String) {
        Self::with_a_plan_of(setup, "")
    }

    /// The same, `rest` after [`PLAN`].
    fn with_a_plan_of(setup: &Setup, rest: &str) -> (Self, String) {
        std::fs::write(setup.dir.path().join("plan"), rest).unwrap();
        let daemon = Self::open(setup);
        daemon.start(setup, "plan", "Make a plan for hello.txt");
        daemon.until("turn.finished", 1);
        let plan = daemon.last_plan();
        (daemon, plan)
    }

    fn last_plan(&self) -> String {
        let plans = self.events("plan.proposed");
        let last = plans.iter().max_by_key(|e| e["seq"].as_i64()).unwrap();
        last["payload"]["planId"].as_str().unwrap().to_owned()
    }

    fn approve(&self, plan: &str) -> Result<Value, String> {
        self.call(
            "harness_plan_decide",
            json!({ "taskId": TASK, "planId": plan, "decision": "approve", "mode": "auto" }),
        )
    }

    fn keep_planning(&self, plan: &str, note: &str) -> Result<Value, String> {
        self.call(
            "harness_plan_decide",
            json!({ "taskId": TASK, "planId": plan, "decision": "keep_planning", "note": note }),
        )
    }

    fn seq(&self, kind: &str) -> Vec<i64> {
        let mut seqs: Vec<i64> = self
            .events(kind)
            .iter()
            .map(|e| e["seq"].as_i64().unwrap())
            .collect();
        seqs.sort_unstable();
        seqs
    }

    /// The task as a window sees it once it subscribes.
    fn task(&self) -> Value {
        let snapshot = self.call("subscribe", Value::Null).unwrap();
        let tasks = snapshot["tasks"].as_array().unwrap();
        let task = tasks.iter().find(|t| t["taskId"] == TASK);
        task.cloned().unwrap_or_default()
    }

    fn mode(&self) -> String {
        let mut changes = self.events("task.mode_changed");
        changes.sort_by_key(|e| e["seq"].as_i64());
        changes.last().map_or("plan".into(), |e| {
            e["payload"]["to"].as_str().unwrap().to_owned()
        })
    }

    fn question_left(&self) -> Value {
        self.call("harness_question_left", json!({ "taskId": TASK }))
            .unwrap()
    }

    fn answer(&self, question: &Value, answers: Value) -> Result<Value, String> {
        self.call(
            "harness_answer_question",
            json!({ "taskId": TASK, "questionId": question, "answers": answers }),
        )
    }

    /// A session in Auto whose turn waits for the answer to a question.
    fn with_a_question(setup: &Setup) -> Self {
        setup.mark("ask", true);
        let daemon = Self::open(setup);
        // Nobody listens, nobody is asked.
        daemon.call("subscribe", Value::Null).unwrap();
        daemon.start(setup, "auto", "Ask me first");
        daemon.until("question.asked", 1);
        daemon
    }
}

/// The journal's reading cuts long payloads: neither the plan to read nor what was decided.
#[test]
fn a_long_plan_is_read_whole_and_approved_after_a_relaunch() {
    let Some(setup) = Setup::new() else { return };
    let rest = "\n- One more step to read before deciding.".repeat(300);
    let (daemon, plan) = Daemon::with_a_plan_of(&setup, &rest);
    drop(daemon);
    let daemon = Daemon::open(&setup);
    let shown = &daemon.events("plan.proposed")[0]["payload"];
    assert_eq!(shown["text"].as_str().unwrap(), format!("{PLAN}{rest}"));
    daemon.approve(&plan).unwrap();
    setup.until_turns(2);
    daemon.until("turn.started", 2);
    let asked = setup.turns()[1]["input"].to_string();
    assert_eq!(asked.matches("One more step to read").count(), 300);
    let decided = &daemon.events("turn.queued_by_user")[0]["payload"];
    assert!(decided["truncated"].is_string());
    assert_eq!(decided["decision"]["plan"], plan);
    assert_eq!(decided["permissionMode"], "auto");
    // Its turn names the decision it runs.
    let started = daemon.events("turn.started");
    let named = |e: &&Value| e["payload"]["admissionId"] == decided["admissionId"];
    assert_eq!(started.iter().filter(named).count(), 1);
}

#[test]
fn a_plan_is_approved_after_a_relaunch_on_the_session_as_it_was() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    drop(daemon);

    let daemon = Daemon::open(&setup);
    settle();
    assert_eq!(setup.turns().len(), 1, "nothing starts by itself");
    assert!(daemon.approve(&plan).unwrap().is_null());
    // The second of two clicks, then the first one sent again.
    assert!(daemon.approve(&plan).unwrap().is_null());
    setup.until_turns(2);
    assert!(daemon.approve(&plan).unwrap().is_null());
    let other = daemon.keep_planning(&plan, "Too late").unwrap_err();
    assert!(other.contains("already used"), "{other}");
    settle();

    let turns = setup.turns();
    assert_eq!(turns.len(), 2);
    let asked = turns[1]["input"].to_string();
    assert!(asked.contains("approved the following plan") && asked.contains(PLAN));
    for field in ["cwd", "model", "effort"] {
        assert_eq!(turns[0][field], turns[1][field], "{field}");
    }
    assert_eq!(
        (&turns[1]["model"], &turns[1]["effort"]),
        (&json!("gpt-test"), &json!("low"))
    );
    assert_eq!(daemon.count("task.engine_changed"), 0);
    // The decision first, then the mode it grants, then its turn.
    let decided = daemon.events("turn.queued_by_user");
    assert_eq!(decided.len(), 1);
    assert_eq!(decided[0]["payload"]["decision"]["plan"], plan);
    let started = daemon.seq("turn.started");
    assert_eq!(started.len(), 2);
    let (decided, granted) = (
        daemon.seq("turn.queued_by_user")[0],
        daemon.seq("task.mode_changed"),
    );
    assert_eq!((granted.len(), daemon.mode()), (1, "auto".into()));
    assert!(decided < granted[0] && granted[0] < started[1]);
}

#[test]
fn a_plan_is_corrected_on_a_closed_session_and_the_old_one_is_refused() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    daemon.close();
    daemon.keep_planning(&plan, "Say bonsoir instead").unwrap();
    daemon.until("turn.finished", 2);
    assert_eq!(daemon.mode(), "plan", "nothing is granted");
    assert!(setup.turns()[1].to_string().contains("Say bonsoir instead"));
    let corrected = daemon.last_plan();
    assert_ne!(corrected, plan);

    // The one seen before the correction runs nothing, the session open or closed.
    assert!(daemon.approve(&plan).is_err());
    daemon.close();
    assert!(daemon.approve(&plan).is_err());
    settle();
    assert_eq!(setup.turns().len(), 2);
    assert_eq!(daemon.mode(), "plan");
    daemon.approve(&corrected).unwrap();
    setup.until_turns(3);
    assert_eq!(daemon.count("plan.proposed"), 2);
}

#[test]
fn a_plan_the_session_moved_past_is_refused_with_nothing_journaled() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    daemon.close();
    setup.mark("plan", false);
    setup.mark("release", true);
    daemon.say("Something else first");
    daemon.until("turn.finished", 2);
    daemon.close();
    let queued = daemon.count("turn.queued_by_user");
    let refused = daemon.approve(&plan).unwrap_err();
    assert!(refused.contains("no longer current"), "{refused}");
    settle();
    assert_eq!(daemon.count("turn.queued_by_user"), queued);
    assert_eq!(setup.turns().len(), 2);
    assert_eq!(daemon.mode(), "plan");
}

#[test]
fn a_stop_between_the_decision_and_its_turn_starts_it_once() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    drop(daemon);
    let cut = |decide: &dyn Fn(&Daemon)| {
        setup.mark("hold_start", true);
        let daemon = Daemon::open(&setup);
        decide(&daemon);
        daemon.until("task.mode_changed", 1);
        drop(daemon);
        setup.mark("hold_start", false);
    };
    cut(&|daemon| drop(daemon.approve(&plan).unwrap()));

    let daemon = Daemon::open(&setup);
    settle();
    assert_eq!(
        daemon.count("turn.queued_by_user"),
        1,
        "the decision is kept"
    );
    assert_eq!(setup.turns().len(), 1, "nothing starts by itself");
    daemon.approve(&plan).unwrap();
    setup.until_turns(2);
    daemon.approve(&plan).unwrap();
    settle();
    assert_eq!(daemon.count("turn.queued_by_user"), 1);
    assert_eq!(daemon.count("turn.started"), 2);
    assert_eq!(setup.turns().len(), 2);
}

#[test]
fn a_decision_cut_before_its_turn_can_be_changed() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    drop(daemon);
    setup.mark("hold_start", true);
    let daemon = Daemon::open(&setup);
    daemon.approve(&plan).unwrap();
    daemon.until("task.mode_changed", 1);
    drop(daemon);
    setup.mark("hold_start", false);

    let daemon = Daemon::open(&setup);
    daemon.keep_planning(&plan, "I changed my mind").unwrap();
    daemon.until("turn.finished", 2);
    let turns = setup.turns();
    assert_eq!(turns.len(), 2, "one execution, of the last decision");
    assert!(turns[1].to_string().contains("I changed my mind"));
    assert!(!turns[1].to_string().contains("approved the following"));
    assert_eq!(daemon.mode(), "plan", "Auto went with the approval");
    assert_eq!(daemon.count("turn.admission_failed"), 1);
}

#[test]
fn a_session_that_does_not_open_leaves_its_plan_waiting_with_the_reason() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    drop(daemon);
    let daemon = Daemon::open(&setup);
    setup.mark("broken", true);
    for attempt in 1..=2 {
        daemon.approve(&plan).unwrap();
        daemon.until("turn.admission_failed", attempt);
        until("the session closed", || daemon.task()["state"] == "closed");
        assert!(daemon.task()["error"].is_string());
        assert_eq!(daemon.mode(), "plan");
    }
    let failed = daemon.events("turn.admission_failed");
    assert!(failed
        .iter()
        .all(|e| !e["payload"]["reason"].as_str().unwrap().is_empty()));
    assert_eq!(daemon.count("turn.started"), 1);

    setup.mark("broken", false);
    daemon.approve(&plan).unwrap();
    setup.until_turns(2);
    daemon.approve(&plan).unwrap();
    settle();
    assert_eq!(setup.turns().len(), 2);
    assert_eq!(daemon.mode(), "auto");
    assert!(setup.turns()[1].to_string().contains(PLAN));
}

#[test]
fn a_released_copy_is_made_again_for_the_plan() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    let created = &daemon.events("task.created")[0];
    let copy = PathBuf::from(created["payload"]["worktree"].as_str().unwrap());
    daemon.close();
    let task = json!({ "taskId": TASK });
    let shown = daemon
        .call("harness_worktree_release_preview", task)
        .unwrap();
    let release = json!({ "taskId": TASK, "previewToken": shown["previewToken"] });
    let released = daemon.call("harness_worktree_release", release).unwrap();
    assert_eq!(released["outcome"], "released", "{released}");
    assert!(!copy.exists());
    daemon.approve(&plan).unwrap();
    setup.until_turns(2);
    assert!(copy.join("notes.txt").exists(), "at the same place");
    assert_eq!(setup.turns()[0]["cwd"], setup.turns()[1]["cwd"]);
}

#[test]
fn an_open_question_can_only_be_answered_or_passed_on_its_own_session() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_question(&setup);
    let other = "desk-goal-2";
    daemon
        .call(
            "harness_start",
            json!({
                "taskId": other, "repo": setup.project, "engine": "codex", "placement": "worktree",
                "permissionMode": "auto", "system": null, "systemDigest": null,
                "consigne": "Ask me first", "attachments": [], "model": "gpt-test",
                "effort": "low", "fast": null,
            }),
        )
        .unwrap();
    let pending = || daemon.call("subscribe", Value::Null).unwrap()["questions"].clone();
    until("both live questions", || {
        pending().as_array().unwrap().len() == 2
    });
    let both = pending();
    let question = |task: &str| {
        both.as_array()
            .unwrap()
            .iter()
            .find(|q| q["taskId"] == task)
            .unwrap()
    };
    let (a, b) = (question(TASK), question(other));
    assert_ne!(a["id"], b["id"]);
    let on_other = |q: &Value, answers| {
        daemon.call(
            "harness_answer_question",
            json!({"taskId": other, "questionId": q["id"], "answers": answers}),
        )
    };
    let answers = json!({"base": ["SQLite"]});
    let wrong_answer = on_other(a, answers.clone());
    let wrong_pass = daemon.answer(&b["id"], json!({}));
    assert!(
        wrong_answer.is_err() && wrong_pass.is_err(),
        "crossed answer: {wrong_answer:?}, crossed dismissal: {wrong_pass:?}"
    );
    assert_eq!(pending(), both);

    on_other(b, json!({})).unwrap();
    assert!(on_other(b, json!({})).is_err());
    assert!(on_other(a, answers.clone()).is_err());
    assert_eq!(pending(), json!([a]));
    daemon.answer(&a["id"], answers.clone()).unwrap();
    assert!(daemon.answer(&a["id"], answers).is_err());
    assert!(on_other(a, json!({})).is_err());
    assert_eq!(pending(), json!([]));
    daemon.until("turn.finished", 1);
    assert_eq!(daemon.count("question.answered"), 1);
    assert_eq!(daemon.count("turn.queued_by_user"), 0);
    let other_events = || {
        daemon
            .call("harness_journal", json!({"taskId": other, "limit": 1000}))
            .unwrap()
    };
    until("other turn finished", || {
        other_events()
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "turn.finished")
    });
    let events = other_events();
    let count = |kind: &str| {
        events
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["kind"] == kind)
            .count()
    };
    assert_eq!(count("question.unanswered"), 1);
    assert_eq!(count("question.answered"), 0);
    assert_eq!(count("turn.queued_by_user"), 0);
    assert_eq!(setup.turns().len(), 2);
}

#[test]
fn a_question_left_by_a_stop_is_answered_once() {
    let Some(setup) = Setup::new() else { return };
    let daemon = Daemon::with_a_question(&setup);
    assert!(
        daemon.question_left().is_null(),
        "it is asked on its session"
    );
    drop(daemon);

    let daemon = Daemon::open(&setup);
    let left = daemon.question_left();
    assert_eq!(left["taskId"], TASK);
    assert_eq!(left["questions"][0]["question"], "Which database?");
    settle();
    assert_eq!(setup.turns().len(), 1, "nothing starts by itself");
    let id = &left["id"];
    for wrong in [json!({"other": ["SQLite"]}), json!({"base": ["a", "b"]})] {
        assert!(daemon.answer(id, wrong).is_err());
    }
    let unknown = daemon.answer(&json!("question-0"), json!({"base": ["SQLite"]}));
    assert!(unknown.unwrap_err().contains("already handled or unknown"));
    assert_eq!(daemon.count("turn.queued_by_user"), 0);

    let answers = json!({ "base": ["SQLite"] });
    daemon.answer(id, answers.clone()).unwrap();
    daemon.answer(id, answers.clone()).unwrap();
    setup.until_turns(2);
    daemon.answer(id, answers).unwrap();
    assert!(daemon.answer(id, json!({ "base": ["Postgres"] })).is_err());
    settle();
    let turns = setup.turns();
    assert_eq!(turns.len(), 2);
    let told = turns[1]["input"].to_string();
    assert!(told.contains("Which database?") && told.contains("Answer: SQLite"));
    assert!(daemon.question_left().is_null());
    assert_eq!(daemon.count("task.mode_changed"), 0, "it grants nothing");
}

#[test]
fn a_question_left_as_the_app_quits_can_be_passed() {
    let Some(setup) = Setup::new() else { return };
    Daemon::with_a_question(&setup).quit();
    let daemon = Daemon::open(&setup);
    let left = daemon.question_left();
    assert_eq!(left["questions"][0]["id"], "base");
    daemon.answer(&left["id"], json!({})).unwrap();
    assert!(daemon.question_left().is_null());
    assert!(daemon.answer(&left["id"], json!({})).is_err());
    settle();
    assert_eq!(setup.turns().len(), 1, "passing it starts nothing");
}

#[test]
fn a_question_stays_when_the_session_does_not_open() {
    let Some(setup) = Setup::new() else { return };
    drop(Daemon::with_a_question(&setup));
    let daemon = Daemon::open(&setup);
    let left = daemon.question_left();
    setup.mark("broken", true);
    let answers = json!({ "base": ["SQLite"] });
    daemon.answer(&left["id"], answers.clone()).unwrap();
    daemon.until("turn.admission_failed", 1);
    until("the session closed", || daemon.task()["state"] == "closed");
    assert_eq!(daemon.question_left(), left);
    setup.mark("broken", false);
    daemon.answer(&left["id"], answers).unwrap();
    setup.until_turns(2);
}

/// The card dies with its turn. Nothing brings its approval back: not a late answer, not the
/// reopening. The engine asks again.
#[test]
fn a_permission_waiting_at_the_stop_is_never_granted() {
    let Some(setup) = Setup::new() else { return };
    setup.mark("protected", true);
    let daemon = Daemon::open(&setup);
    daemon.call("subscribe", Value::Null).unwrap();
    daemon.start(&setup, "auto", "Write the settings");
    daemon.until("permission.card", 1);
    let created = &daemon.events("task.created")[0];
    let settings = PathBuf::from(created["payload"]["worktree"].as_str().unwrap()).join(".env");
    let card = daemon.events("permission.card")[0]["payload"]["id"].clone();
    drop(daemon);

    let daemon = Daemon::open(&setup);
    let snapshot = daemon.call("subscribe", Value::Null).unwrap();
    assert_eq!(snapshot["cards"], json!([]));
    let allow = json!({ "cardId": card, "decision": "allow", "scope": "once" });
    let refused = daemon.call("harness_answer", allow).unwrap_err();
    assert!(refused.contains("already handled or unknown"), "{refused}");
    daemon.say("Go on");
    daemon.until("permission.card", 2);
    settle();
    let cards = daemon.events("permission.card");
    assert!(cards.iter().any(|e| e["payload"]["id"] != card));
    let granted = daemon.events("permission.decided");
    assert!(
        granted.iter().all(|e| e["payload"]["id"] != card),
        "{granted:?}"
    );
    assert_eq!(std::fs::read_to_string(settings).unwrap(), "MODE=0\n");
}

#[test]
fn an_unknown_or_deleted_task_decides_nothing() {
    let Some(setup) = Setup::new() else { return };
    let (daemon, plan) = Daemon::with_a_plan(&setup);
    daemon
        .call("harness_delete", json!({ "taskId": TASK }))
        .unwrap();
    assert!(daemon.approve(&plan).is_err());
    let answered = daemon.answer(&json!("question-1"), json!({ "base": ["SQLite"] }));
    assert!(answered.is_err());
    settle();
    assert_eq!(setup.turns().len(), 1);
}
