//! A session whose engine ends, with the scripted ACP agent of `orcharness-kernel-engine-acp`:
//! killed between two turns, dead at every start, dead during a turn.
use crate::attachments::Turn;
use crate::engines::{self, AccountId};
use crate::hub::TaskState;
use crate::session::TaskView;
use crate::workspace::Placement;
use crate::HarnessHost;
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_store::journal::Event;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

#[test]
fn fresh_context_does_not_forget_the_original_claude_account() {
    use orcharness_kernel_core::engine::{Engine, EngineError, EngineStep, ToolResult};
    use serde_json::json;

    struct Identity(Option<&'static str>);
    impl Engine for Identity {
        fn name(&self) -> &str {
            "identity-only"
        }
        fn native_session_identity(&self) -> Option<String> {
            self.0.map(str::to_owned)
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            unreachable!()
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            unreachable!()
        }
    }

    let event = |seq, kind: &str, payload| Event {
        task_id: "desk-fresh-1".into(),
        seq,
        turn: None,
        ts_ms: seq,
        kind: kind.into(),
        payload,
    };
    let events = [
        event(
            1,
            "engine.claude.session",
            json!({"sessionId":"old","accountBinding":"A"}),
        ),
        event(
            2,
            "turn.queued_by_user",
            json!({"admissionId":"1","freshContext":true}),
        ),
        event(3, "task.reopened", json!({"recap":""})),
    ];
    assert!(super::native_session(&events, "claude").is_none());
    for changed in [None, Some("B")] {
        assert!(super::require_original_account(&events, &Identity(changed)).is_err());
    }
    super::require_original_account(&events, &Identity(Some("A"))).unwrap();
}

fn repository(dir: &Path) -> PathBuf {
    let repo = dir.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "."],
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-q",
            "-m",
            "init",
        ],
    ] {
        assert!(Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }
    repo
}

fn turn(consigne: &str) -> Turn {
    Turn {
        runtime: None,
        review: None,
        request_review: false,
        unattended: false,
        attended: false,
        output_schema: None,
        limits: Default::default(),
        consigne: consigne.into(),
        attachments: Vec::new(),
        images: Vec::new(),
        model: None,
        permission_mode: None,
    }
}

#[test]
fn keyed_send_runs_once_and_journals_its_admission_without_mail() {
    let Some(bench) = Bench::start("desk-keyed-run", "text") else {
        return;
    };
    let identity = crate::attachments::RequestIdentity {
        key_digest: "a".repeat(64),
        request_digest: "b".repeat(64),
        expected_turn: None,
        decision: None,
    };
    bench
        .host
        .send_keyed(bench.task, turn("keyed"), &identity)
        .unwrap();
    bench
        .host
        .send_keyed(bench.task, turn("keyed"), &identity)
        .unwrap();
    assert!(bench.idle().is_none());
    let events = bench.events();
    let admitted = events
        .iter()
        .find(|e| e.kind == "turn.queued_by_user")
        .unwrap();
    let id = admitted.payload["admissionId"].as_str().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn.started" && e.payload["admissionId"] == id)
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.kind == "turn.queued_by_user")
            .count(),
        1
    );
    bench
        .host
        .send_keyed(bench.task, turn("keyed"), &identity)
        .unwrap();
    assert_eq!(bench.count("turn.queued_by_user"), 1);
}

fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !done() {
        assert!(Instant::now() < deadline, "waited in vain: {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A session of the scripted agent playing `kind`, and where it logs.
struct Bench {
    dir: tempfile::TempDir,
    host: HarnessHost,
    task: &'static str,
}

impl Bench {
    fn start(task: &'static str, kind: &str) -> Option<Self> {
        Self::start_with(task, kind, &[])
    }

    /// `settings`: more `KEY=VALUE` settings of the scripted agent.
    fn start_with(task: &'static str, kind: &str, settings: &[&str]) -> Option<Self> {
        // Skipped, and said, without a sandbox backend.
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        if orcharness_kernel_python::find_python().is_none() {
            orcharness_kernel_sandbox::testing::skip(
                "the scripted agent is a Python 3 script, not found here",
            );
            return None;
        }
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let repo = repository(dir.path());
        engines::unsandboxed(&data);
        let host = HarnessHost::open(data);
        let bench = Self { dir, host, task };
        bench
            .host
            .start(
                task.into(),
                &repo,
                engines::scripted_with(kind, &bench.log(), settings),
                AccountId::default(),
                None,
                Placement::Worktree,
                PermissionMode::Auto,
                turn("Hello"),
                false,
            )
            .unwrap();
        bench.idle();
        Some(bench)
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("agent.log")
    }

    fn view(&self) -> TaskView {
        self.host.sessions().unwrap()[self.task].view()
    }

    /// The turn ended; its error, if any.
    fn idle(&self) -> Option<String> {
        wait_for("the end of the turn", || {
            self.view().state == TaskState::Idle
        });
        self.view().error
    }

    fn send(&self, consigne: &str) -> Option<String> {
        self.host.send(self.task, turn(consigne)).unwrap();
        self.idle()
    }

    fn events(&self) -> Vec<Event> {
        let harness = &self.host.ready_ref().unwrap().harness;
        harness.journal().task_events(self.task).unwrap()
    }

    fn kinds(&self) -> Vec<String> {
        self.events().into_iter().map(|e| e.kind).collect()
    }

    fn count(&self, kind: &str) -> usize {
        self.kinds().iter().filter(|k| *k == kind).count()
    }

    fn event(&self, kind: &str) -> Event {
        self.events()
            .into_iter()
            .find(|e| e.kind == kind)
            .unwrap_or_else(|| panic!("{kind} missing: {:?}", self.kinds()))
    }

    /// Kills the agent and waits until nothing of it runs but its exit status.
    fn kill_agent(&self) {
        let pid = std::fs::read_to_string(self.dir.path().join("agent.log.pid")).unwrap();
        let pid = pid.trim();
        assert!(Command::new("kill")
            .args(["-9", pid])
            .status()
            .unwrap()
            .success());
        wait_for("the end of the agent", || {
            let state = Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .unwrap();
            let state = String::from_utf8_lossy(&state.stdout);
            state.trim().is_empty() || state.trim().starts_with('Z')
        });
    }

    fn close(&self) {
        self.host.close(self.task).unwrap();
        wait_for("the closed session", || {
            self.view().state == TaskState::Closed
        });
    }
}

#[test]
fn an_engine_killed_between_two_turns_is_started_again_from_a_recap() {
    let Some(bench) = Bench::start("desk-restart-a", "text") else {
        return;
    };
    assert_eq!(bench.view().error, None);
    bench.kill_agent();

    assert_eq!(bench.send("Once more"), None);
    let kinds = bench.kinds();
    let at = |kind: &str| kinds.iter().rposition(|k| k == kind).unwrap();
    assert!(at("task.engine_exited") < at("task.engine_restarted"));
    assert!(at("task.engine_restarted") < at("turn.finished"));
    assert_eq!(bench.count("turn.finished"), 2);
    // Why: killed, between two turns.
    let exited = bench.event("task.engine_exited");
    assert_eq!(exited.turn, None);
    assert_eq!(exited.payload["engine"], "scripted");
    assert_eq!(exited.payload["signal"], 9);
    let restarted = bench.event("task.engine_restarted").payload;
    assert_eq!(
        (
            &restarted["number"],
            &restarted["recent"],
            &restarted["max"]
        ),
        (&1.into(), &1.into(), &3.into())
    );
    assert_eq!(restarted["resume"], "recap");
    let recap = restarted["recap"].as_str().unwrap();
    assert!(recap.contains("Your engine process stopped"), "{recap}");
    assert!(recap.contains("Turn 1 request:\nHello"), "{recap}");
    // The new agent read that recap ahead of the message.
    let log = std::fs::read_to_string(bench.log()).unwrap();
    assert_eq!(log.matches("\"received\": \"initialize\"").count(), 2);
    let prompts: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("\"received\": \"session/prompt\""))
        .collect();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[1].contains("Your engine process stopped") && prompts[1].contains("Once more"));
    // The thread says it.
    let transcript = serde_json::to_string(&bench.host.transcript(bench.task).unwrap()).unwrap();
    assert!(transcript.contains("task.engine_restarted"), "{transcript}");
    bench.close();
}

/// A kernel engine's session says so in its view, and its journal at every start,
/// a restart included, before the engine's first turn.
#[test]
fn a_session_states_its_isolation_in_its_view_and_at_every_engine_start() {
    let Some(bench) = Bench::start("desk-isolation-a", "text") else {
        return;
    };
    assert_eq!(bench.view().isolation, engines::Isolation::Kernel);
    let view = serde_json::to_value(bench.view()).unwrap();
    assert_eq!(view["isolation"], "kernel");
    bench.kill_agent();
    assert_eq!(bench.send("Once more"), None);
    let facts: Vec<Event> = bench
        .events()
        .into_iter()
        .filter(|e| e.kind == "engine.scripted.isolation")
        .collect();
    assert_eq!(facts.len(), 2, "{:?}", bench.kinds());
    assert!(facts
        .iter()
        .all(|e| e.payload == serde_json::json!({ "isolation": "kernel" })));
    let kinds = bench.kinds();
    let first = |kind: &str| kinds.iter().position(|k| k == kind).unwrap();
    assert!(first("engine.scripted.isolation") < first("turn.started"));
    bench.close();
}

#[test]
fn an_engine_that_dies_at_every_start_is_given_up_after_three_restarts() {
    let Some(bench) = Bench::start("desk-restart-b", "text") else {
        return;
    };
    std::fs::write(bench.dir.path().join("agent.log.broken"), "").unwrap();
    bench.kill_agent();

    for n in 1..=3 {
        let error = bench.send(&format!("Attempt {n}")).unwrap();
        assert!(error.contains("could not be restarted"), "{error}");
        assert!(error.contains("at most 3 times in 5 min"), "{error}");
    }
    let error = bench.send("Attempt 4").unwrap();
    assert!(
        error.contains("was already restarted 3 times in 5 min") && error.contains("model picker"),
        "{error}"
    );
    assert_eq!(bench.count("task.engine_exited"), 1);
    assert_eq!(bench.count("task.engine_restart_failed"), 3);
    assert_eq!(bench.count("task.engine_restart_refused"), 1);
    // No turn ran on an engine that never started.
    assert_eq!(bench.count("turn.started"), 1);
    let failed = bench.event("task.engine_restart_failed").payload;
    assert!(
        failed["error"].as_str().unwrap().contains("cannot start"),
        "{failed}"
    );
    // The session stays readable, and open.
    assert_eq!(bench.view().state, TaskState::Idle);
    let transcript = serde_json::to_string(&bench.host.transcript(bench.task).unwrap()).unwrap();
    assert!(transcript.contains("task.engine_restart_refused"));
    bench.close();
}

#[test]
fn an_engine_that_dies_during_a_turn_fails_it_with_the_cause_then_the_next_turn_runs() {
    // The agent dies during its first turn only.
    let Some(bench) = Bench::start("desk-restart-c", "crash") else {
        return;
    };
    let error = bench.view().error.unwrap();
    assert!(error.contains("stopped during the turn"), "{error}");
    assert!(error.contains("code 3") && error.contains("The next message starts it again"));
    assert!(!error.contains("sk-ant-api03"), "{error}");
    let exited = bench.event("task.engine_exited");
    assert_eq!(exited.turn, Some(1));
    assert_eq!(exited.payload["code"], 3);
    let stderr = exited.payload["stderr"].as_str().unwrap();
    assert!(
        stderr.contains("out of memory, token [secret expurgé]"),
        "{stderr}"
    );
    assert_eq!(bench.count("turn.failed"), 1);

    // The failed turn is not played again: the next message runs on a new agent.
    assert_eq!(bench.send("Resume now"), None);
    assert_eq!(bench.count("turn.started"), 2);
    assert_eq!(bench.count("task.engine_restarted"), 1);
    let finished = bench
        .events()
        .into_iter()
        .rfind(|e| e.kind == "turn.finished")
        .unwrap();
    assert_eq!(finished.turn, Some(2));
    let recap = bench.event("task.engine_restarted").payload["recap"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(recap.contains("Turn 1 failed:"), "{recap}");
    bench.close();
}

/// An instance billed to the API: its key is read from the vault and masked before its
/// engine starts, at the first start and at a restart, a rotated key included.
#[test]
fn the_key_of_an_instance_is_masked_at_every_start_of_its_engine() {
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    const KEY: &str = "kx7Qw9ZpLm3Rt8Vb2Nc5Hd";
    const ROTATED: &str = "Yt4Jg6Ws1Ue0Oi9Pa3Ld";
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let repo = repository(dir.path());
    engines::unsandboxed(&data);
    let host = HarnessHost::open(data.clone());
    let view = host
        .add_provider_instance(crate::providers::InstanceAdd {
            driver: "claude".into(),
            label: "Clé".into(),
            auth: crate::providers::AuthMethod::ApiKey,
            endpoint: None,
            api_key: Some(KEY.into()),
        })
        .unwrap();
    let claude = engines::EngineChoice::parse("claude").unwrap();
    let bound = host
        .bind_instance(claude, Some(&view.id), &AccountId::default())
        .unwrap();
    let ready = host.ready_ref().unwrap();
    let harness = std::sync::Arc::clone(&ready.harness);
    let mut task = harness.create_task(&repo, "desk-mask-1", "HEAD").unwrap();
    // The scripted agent stands for the engine: what is checked is what comes before it.
    let launch = super::Launch {
        engine: engines::scripted("text", &dir.path().join("agent.log")),
        bound,
        data_dir: data.clone(),
        flags: ready.flags.clone(),
        delegates: false,
        workers: false,
        worker_notes: None,
        updates: std::sync::Arc::default(),
    };
    let task_id = task.id.clone();
    let leaked = |value: &str| {
        harness
            .record_engine_fact(
                &task_id,
                "scripted",
                "echo",
                serde_json::json!({ "v": value }),
            )
            .unwrap();
        let events = harness.journal().task_events(&task_id).unwrap();
        serde_json::to_string(&events.last().unwrap().payload)
            .unwrap()
            .contains(value)
    };
    // Control: unknown to the harness before its engine starts.
    assert!(leaked(KEY));
    drop(launch.connect(&harness, &mut task, None, false).unwrap());
    assert!(!leaked(KEY), "masked from the first start");
    host.update_provider_instance(crate::providers::InstanceUpdate {
        instance: view.id.to_string(),
        label: None,
        enabled: None,
        api_key: Some(ROTATED.into()),
    })
    .unwrap();
    // A restart reads the vault again: the new key is masked, the old one still is.
    drop(
        launch
            .connect(&harness, &mut task, Some("recap".into()), false)
            .unwrap(),
    );
    assert!(!leaked(ROTATED) && !leaked(KEY));
    harness.close_task(task).unwrap();
}

#[test]
fn a_resumed_session_goes_on_with_the_model_journaled_for_its_engine() {
    let Some(bench) = Bench::start_with("desk-model", "text", &["FAKE_MODELS=1"]) else {
        return;
    };
    let mut chosen = turn("On m2");
    chosen.model = Some(orcharness_kernel_core::engine::ModelChoice {
        model_context: Default::default(),
        model: Some("m2".into()),
        effort: Some("high".into()),
        fast: None,
    });
    bench.host.send(bench.task, chosen).unwrap();
    assert_eq!(bench.idle(), None);
    bench.close();
    std::fs::remove_file(bench.log()).unwrap();
    bench
        .host
        .resume(
            bench.task.into(),
            engines::scripted_with("text", &bench.log(), &["FAKE_MODELS=1"]),
            None,
            None,
            turn("Once more"),
            false,
        )
        .unwrap();
    assert_eq!(bench.idle(), None);
    let log = std::fs::read_to_string(bench.log()).unwrap();
    assert!(
        log.lines()
            .any(|line| line.contains("session/set_config_option")
                && line.contains("\"value\": \"m2\"")),
        "{log}"
    );
    bench.close();
}

#[test]
fn only_the_model_the_acp_agent_confirms_is_journaled() {
    let Some(bench) = Bench::start_with(
        "desk-model-confirmed",
        "text",
        &[
            "FAKE_MODELS=1",
            "FAKE_HOLD_MODEL=m2",
            "FAKE_RESOLVE_MODEL=m2:m1",
        ],
    ) else {
        return;
    };
    let mut chosen = turn("With a renamed model");
    chosen.model = Some(orcharness_kernel_core::engine::ModelChoice {
        model_context: Default::default(),
        model: Some("m2".into()),
        effort: Some("high".into()),
        fast: Some("fast".into()),
    });
    bench.host.send(bench.task, chosen).unwrap();
    wait_for("the agent to receive the change", || {
        std::fs::read_to_string(bench.log()).is_ok_and(|log| {
            log.lines().any(|line| {
                line.contains("session/set_config_option") && line.contains("\"value\": \"m2\"")
            })
        })
    });
    assert_eq!(bench.count("task.model_selected"), 0);
    std::fs::write(bench.log().with_extension("log.model-release"), "").unwrap();
    assert_eq!(bench.idle(), None);
    assert_eq!(bench.count("task.model_selected"), 1);
    assert_eq!(
        bench.event("task.model_selected").payload,
        serde_json::json!({"engine": "scripted", "model": "m1", "effort": null, "fast": null})
    );
    bench.close();
}

/// A session reopened on a model its ACP agent took at `set_model` and refused when the
/// turn starts: that turn fails once, saying to choose another model, its message never
/// sent again; the next message without a model runs on the agent's defaults.
#[test]
fn a_journaled_model_refused_when_the_turn_starts_fails_it_then_the_defaults_run() {
    let Some(bench) = Bench::start_with("desk-model-gone", "text", &["FAKE_MODELS=1"]) else {
        return;
    };
    let mut chosen = turn("On m2");
    chosen.model = Some(orcharness_kernel_core::engine::ModelChoice {
        model_context: Default::default(),
        model: Some("m2".into()),
        effort: Some("high".into()),
        fast: None,
    });
    bench.host.send(bench.task, chosen).unwrap();
    assert_eq!(bench.idle(), None);
    bench.close();
    std::fs::remove_file(bench.log()).unwrap();
    bench
        .host
        .resume(
            bench.task.into(),
            engines::scripted_with(
                "text",
                &bench.log(),
                &["FAKE_MODELS=1", "FAKE_REFUSE_MODEL=m2"],
            ),
            None,
            None,
            turn("Once more"),
            false,
        )
        .unwrap();
    let error = bench.idle().expect("the turn on the refused model fails");
    assert!(
        error.contains("refused the chosen model") && error.contains("Choose another one"),
        "{error}"
    );
    let notice = bench.event("engine.scripted.model_not_restored").payload;
    assert_eq!(notice["model"], "m2");
    // ACP confirmed the model only. The original picker effort was never applied.
    assert!(notice["effort"].is_null());
    assert_eq!(
        notice["kept"],
        serde_json::json!({"model": null, "effort": null, "fast": null})
    );
    assert_eq!(bench.send("Afterwards"), None);
    let log = std::fs::read_to_string(bench.log()).unwrap();
    let lines = |what: &[&str]| {
        log.lines()
            .filter(|line| what.iter().all(|w| line.contains(w)))
            .count()
    };
    // Sent once each: the refused turn's message never, the next one on the defaults.
    assert_eq!(lines(&["session/prompt", "Once more"]), 0, "{log}");
    assert_eq!(lines(&["session/prompt", "Afterwards"]), 1, "{log}");
    assert_eq!(
        lines(&["session/set_config_option", "\"value\": \"m2\""]),
        1,
        "{log}"
    );
    let events = bench.events();
    let count = |kind: &str| events.iter().filter(|e| e.kind == kind).count();
    // Hello, On m2, Once more (failed), Afterwards.
    assert_eq!((count("turn.started"), count("turn.failed")), (4, 1));
    let failed = events
        .iter()
        .find(|event| event.kind == "turn.failed")
        .unwrap();
    assert!(
        failed.payload["error"]
            .as_str()
            .unwrap()
            .contains("Choose another one"),
        "{failed:?}"
    );
    bench.close();
}

/// A message queued without a model and recovered when the session is reopened runs on
/// the model journaled for the engine (`m2`), before the resume message, which runs on
/// the one it names (`m1`, the agent's default): through the durable queue.
#[test]
fn a_recovered_message_runs_on_the_journaled_model_before_the_resume_names_another() {
    let Some(bench) = Bench::start_with("desk-model-queue", "text", &["FAKE_MODELS=1"]) else {
        return;
    };
    let m = |model: &str| {
        Some(orcharness_kernel_core::engine::ModelChoice {
            model_context: Default::default(),
            model: Some(model.into()),
            effort: None,
            fast: None,
        })
    };
    let mut chosen = turn("On m2");
    chosen.model = m("m2");
    bench.host.send(bench.task, chosen).unwrap();
    assert_eq!(bench.idle(), None);
    bench.close();
    // Accepted, then the host stopped before running it.
    bench
        .host
        .ready_ref()
        .unwrap()
        .harness
        .journal()
        .append(
            bench.task,
            None,
            "turn.queued_by_user",
            serde_json::json!({"admissionId": "lost", "consigne": "Lost turn", "attachments": [],
                "runtime": null, "review": null, "requestReview": false,
                "permissionMode": null, "model": null}),
        )
        .unwrap();
    std::fs::remove_file(bench.log()).unwrap();
    let mut resume = turn("Once more");
    resume.model = m("m1");
    bench
        .host
        .resume(
            bench.task.into(),
            engines::scripted_with("text", &bench.log(), &["FAKE_MODELS=1"]),
            None,
            None,
            resume,
            false,
        )
        .unwrap();
    wait_for("both turns", || bench.count("turn.finished") == 4);
    assert_eq!(bench.idle(), None);
    let log = std::fs::read_to_string(bench.log()).unwrap();
    let at = |what: &[&str]| {
        log.lines()
            .position(|line| what.iter().all(|w| line.contains(w)))
            .unwrap_or_else(|| panic!("{what:?} missing: {log}"))
    };
    let set = |model: &str| format!("\"value\": \"{model}\"");
    let (set_m2, set_m1) = (
        at(&["session/set_config_option", &set("m2")]),
        at(&["session/set_config_option", &set("m1")]),
    );
    let (lost, resumed) = (
        at(&["session/prompt", "Lost turn"]),
        at(&["session/prompt", "Once more"]),
    );
    assert!(set_m2 < lost && lost < set_m1 && set_m1 < resumed, "{log}");
    bench.close();
}

/// An engine with a catalog: it refuses any other model, and keeps the effort it is given.
/// Its defaults (no model) are always there.
struct Picky {
    catalog: &'static [&'static str],
    set: Option<orcharness_kernel_core::engine::ModelChoice>,
}

impl orcharness_kernel_core::engine::Engine for Picky {
    fn name(&self) -> &str {
        "picky"
    }
    fn set_model(
        &mut self,
        choice: &orcharness_kernel_core::engine::ModelChoice,
    ) -> Result<(), orcharness_kernel_core::engine::EngineError> {
        if choice
            .model
            .as_deref()
            .is_some_and(|model| !self.catalog.contains(&model))
        {
            return Err(orcharness_kernel_core::engine::EngineError(
                "model missing from the catalog".into(),
            ));
        }
        self.set = Some(choice.clone());
        Ok(())
    }
    fn start_turn(
        &mut self,
        _consigne: &str,
    ) -> Result<(), orcharness_kernel_core::engine::EngineError> {
        Ok(())
    }
    fn next(
        &mut self,
        _last: Option<orcharness_kernel_core::engine::ToolResult>,
    ) -> Result<
        orcharness_kernel_core::engine::EngineStep,
        orcharness_kernel_core::engine::EngineError,
    > {
        Ok(orcharness_kernel_core::engine::EngineStep::Done)
    }
}

fn picky_harness(dir: &Path) -> (orcharness_kernel_core::Harness, PathBuf) {
    use orcharness_kernel_core::permissions::{Decision, StaticApprover};
    use orcharness_kernel_core::{HarnessConfig, NullSink};
    let repo = repository(dir);
    let harness = orcharness_kernel_core::Harness::open(
        HarnessConfig::new(dir.join("data")),
        std::sync::Arc::new(StaticApprover(Decision::Allow)),
        std::sync::Arc::new(NullSink),
    )
    .unwrap();
    (harness, repo)
}

/// The journaled model and effort are restored when the engine accepts them; one gone
/// from its catalog is journaled as not restored and the turn runs on the engine's
/// defaults. A named model the engine refuses fails its turn and never stays the
/// session's: the next turn without a model runs on the defaults.
#[test]
fn a_model_the_engine_refuses_never_blocks_the_next_message() {
    use orcharness_kernel_core::engine::ModelChoice;
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (harness, repo) = picky_harness(dir.path());
    let mut task = harness.create_task(&repo, "picky", "HEAD").unwrap();
    let choice = |model: &str| ModelChoice {
        model_context: Default::default(),
        model: Some(model.into()),
        effort: Some("high".into()),
        fast: None,
    };
    let journaled = |model: &str| super::Models {
        id: "picky",
        session: Some(choice(model)),
        applied: None,
    };
    let mut engine = Picky {
        catalog: &["m2"],
        set: None,
    };
    let notices = |harness: &orcharness_kernel_core::Harness| {
        harness
            .journal()
            .task_events("picky")
            .unwrap()
            .into_iter()
            .filter(|e| e.kind == "engine.picky.model_not_restored")
            .map(|e| e.payload)
            .collect::<Vec<_>>()
    };

    let mut models = journaled("m2");
    models
        .choose(&harness, &mut task, &mut engine, None)
        .unwrap();
    assert_eq!(engine.set, Some(choice("m2")));

    let mut models = journaled("gone");
    models
        .choose(&harness, &mut task, &mut engine, None)
        .unwrap();
    assert_eq!(engine.set, Some(ModelChoice::default()));
    assert_eq!(models.session, None);
    assert_eq!(notices(&harness)[0]["model"], "gone");

    let mut models = journaled("m2");
    models
        .choose(&harness, &mut task, &mut engine, None)
        .unwrap();
    let named = models.choose(&harness, &mut task, &mut engine, Some(choice("other")));
    assert!(named.is_err());
    assert_eq!(notices(&harness)[1]["model"], "other");
    models
        .choose(&harness, &mut task, &mut engine, None)
        .unwrap();
    assert_eq!(engine.set, Some(ModelChoice::default()));
    // Never journaled as the session's: a reopened session goes on with the defaults.
    let events = harness.journal().task_events("picky").unwrap();
    assert_eq!(super::journaled_model(&events, "picky").unwrap(), None);
    harness.close_task(task).unwrap();
}

/// A Claude Code that accepts the journaled model then refuses its effort keeps neither:
/// it is set back to its default model, and the notice says both are the defaults.
#[test]
fn claude_refusing_the_journaled_effort_after_its_model_keeps_neither() {
    use orcharness_kernel_core::engine::{Engine, ModelChoice};
    use orcharness_kernel_engine_claude::engine::ClaudeEngine;
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip(
            "the fake CLI is a Python 3 script, not found here",
        );
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (harness, repo) = picky_harness(dir.path());
    let mut task = harness.create_task(&repo, "claude-effort", "HEAD").unwrap();
    let log = dir.path().join("fake.log");
    let mut config = orcharness_kernel_engine_claude::ClaudeConfig::isolated(dir.path());
    // Its settings through `env`: other tests of this process run other fakes.
    config.program = vec![
        "/usr/bin/env".into(),
        format!("FAKE_LOG={}", log.display()).into(),
        "FAKE_SIGNED_IN=1".into(),
        "FAKE_REFUSE_EFFORT=1".into(),
        format!(
            "FAKE_CLAUDE_VERSION={}",
            orcharness_kernel_engine_claude::CLAUDE_VERSION
        )
        .into(),
        python.into(),
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../kernel/engine-claude/tests/fake_claude.py"
        )
        .into(),
    ];
    config.request_timeout = Duration::from_secs(10);
    let mut engine = ClaudeEngine::connect(config, Duration::from_secs(20)).unwrap();
    engine.set_cwd(task.worktree.path.clone());
    engine.warm().unwrap();
    let mut models = super::Models {
        id: "claude",
        session: Some(ModelChoice {
            model_context: Default::default(),
            model: Some("claude-opus-5-5".into()),
            effort: Some("max".into()),
            fast: None,
        }),
        applied: None,
    };
    models
        .apply_session(&harness, &mut task, &mut engine)
        .unwrap();
    assert_eq!(models.applied, Some(ModelChoice::default()));
    let events = harness.journal().task_events("claude-effort").unwrap();
    let notice = &events
        .iter()
        .find(|e| e.kind == "engine.claude.model_not_restored")
        .expect("refusal journaled")
        .payload;
    assert_eq!(notice["model"], "claude-opus-5-5");
    assert_eq!(notice["effort"], "max");
    assert_eq!(
        notice["kept"],
        serde_json::json!({"model": null, "effort": null, "fast": null})
    );
    // The process was set to the model, refused the effort, then set back to its default.
    let asked: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|entry| entry["received"]["request"]["subtype"] == "set_model")
        .map(|entry| {
            entry["received"]["request"]["model"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(asked, ["claude-opus-5-5", "default"]);
    drop(engine);
    harness.close_task(task).unwrap();
}

/// A turn with images whose model the engine refuses as the turn starts: the images are
/// given to the engine, then taken back, and the session goes back to the engine's
/// defaults, as for a turn without images.
#[test]
fn a_turn_with_images_whose_model_is_refused_releases_them_and_resets_the_choice() {
    use orcharness_kernel_core::engine::{
        Engine, EngineError, EngineStep, ModelChoice, ToolResult,
    };
    use orcharness_kernel_core::image::ToolImage;
    use std::sync::{Arc, Mutex};
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    /// Takes images, and refuses its model when the turn starts.
    struct Refusing {
        images: Arc<Mutex<Vec<usize>>>,
        set: Arc<Mutex<Vec<ModelChoice>>>,
    }
    impl Engine for Refusing {
        fn name(&self) -> &str {
            "scripted"
        }
        fn attach_images(&mut self, images: Vec<ToolImage>) -> Result<(), EngineError> {
            self.images.lock().unwrap().push(images.len());
            Ok(())
        }
        fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
            self.set.lock().unwrap().push(choice.clone());
            Ok(())
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Err(EngineError("model m2 refused".into()))
        }
        fn model_refused(&self) -> bool {
            true
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(EngineStep::Done)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let repo = repository(dir.path());
    engines::unsandboxed(&data);
    let host = HarnessHost::open(data.clone());
    let codex = engines::EngineChoice::parse("codex").unwrap();
    let bound = host
        .bind_instance(codex, None, &AccountId::default())
        .unwrap();
    let ready = host.ready_ref().unwrap();
    let harness = std::sync::Arc::clone(&ready.harness);
    let mut task = harness
        .create_task(&repo, "desk-img-refused", "HEAD")
        .unwrap();
    let (images, set) = (Arc::default(), Arc::default());
    let m2 = ModelChoice {
        model_context: Default::default(),
        model: Some("m2".into()),
        effort: Some("high".into()),
        fast: None,
    };
    let mut live = super::LiveEngine {
        launch: super::Launch {
            engine: engines::scripted("text", &dir.path().join("agent.log")),
            bound,
            data_dir: data,
            flags: ready.flags.clone(),
            delegates: false,
            workers: false,
            worker_notes: None,
            updates: std::sync::Arc::default(),
        },
        engine: Some(Box::new(Refusing {
            images: Arc::clone(&images),
            set: Arc::clone(&set),
        })),
        ended: None,
        renew: false,
        prepared_resume_mode: None,
        budget: Default::default(),
        models: super::Models {
            id: "scripted",
            session: Some(m2.clone()),
            applied: Some(m2),
        },
    };
    let image =
        ToolImage::from_data_url(&crate::attachments::tests::png_url(64, 48), "capture.png")
            .unwrap();
    let error = live
        .run_turn(
            &harness,
            &mut task,
            Turn {
                images: vec![image],
                ..turn("See this")
            },
            None,
            false,
        )
        .unwrap_err();
    assert!(error.contains("refused the chosen model"), "{error}");
    assert_eq!(*images.lock().unwrap(), [1, 0]);
    assert_eq!(set.lock().unwrap().last(), Some(&ModelChoice::default()));
    assert_eq!(live.models.session, None);

    // The failed start left model_refused set. The next attempt stops before the
    // engine can reset that flag, after a new choice has been made.
    let m1 = ModelChoice {
        model: Some("m1".into()),
        ..ModelChoice::default()
    };
    let mut next = turn("Do not start");
    next.model = Some(m1.clone());
    task.turn_control().stop("stopped by the operator");
    let error = live
        .run_turn(&harness, &mut task, next, None, false)
        .unwrap_err();
    assert!(error.contains("stopped by the operator"), "{error}");
    assert_eq!(live.models.session, Some(m1.clone()), "{error}");
    assert_eq!(set.lock().unwrap().last(), Some(&m1));
    harness.close_task(task).unwrap();
}

/// Under `runtime.context`, the engine knows orcharness compacts before it starts on
/// the session it loads again: the SDK bridge reads that setting once, as it starts.
#[test]
fn a_session_loaded_again_knows_the_runtime_context_before_it_starts() {
    use orcharness_kernel_core::engine::{Engine, EngineError, EngineStep, ToolResult};
    use std::sync::{Arc, Mutex};
    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none() {
        return;
    }
    struct Recording(Arc<Mutex<Vec<&'static str>>>);
    impl Engine for Recording {
        fn name(&self) -> &str {
            "scripted"
        }
        fn loads_sessions(&self) -> bool {
            true
        }
        fn supports_runtime(&self) -> bool {
            true
        }
        fn enable_runtime(&mut self, _: &str) -> Result<(), EngineError> {
            self.0.lock().unwrap().push("runtime");
            Ok(())
        }
        fn restore_session(&mut self, _: &str) -> Result<(), EngineError> {
            self.0.lock().unwrap().push("restore");
            Ok(())
        }
        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }
        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(EngineStep::Done)
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (harness, repo) = picky_harness(dir.path());
    let mut task = harness
        .create_task(&repo, "resume-runtime", "HEAD")
        .unwrap();
    let options = orcharness_kernel_core::harness::RuntimeOptions {
        context: true,
        ..Default::default()
    };
    harness.configure_runtime(&mut task, options).unwrap();
    harness
        .record_engine_fact(
            &task.id,
            "scripted",
            "session",
            serde_json::json!({ "sessionId": "S1" }),
        )
        .unwrap();
    let calls = Arc::default();
    let mut engine = Recording(Arc::clone(&calls));
    assert!(super::resume_natively(
        &harness,
        &task,
        "scripted",
        &mut engine
    ));
    assert_eq!(*calls.lock().unwrap(), ["runtime", "restore"]);
    harness.close_task(task).unwrap();
}

#[test]
fn a_claude_model_change_previews_the_cached_prefix_before_the_engine_changes() {
    use orcharness_kernel_core::engine::{
        Engine, EngineError, EngineStep, ModelChoice, ToolResult,
    };
    use orcharness_kernel_core::Harness;
    use serde_json::json;

    struct Inspect<'a> {
        harness: &'a Harness,
        task: &'a str,
    }

    impl Engine for Inspect<'_> {
        fn name(&self) -> &str {
            "Claude fixture"
        }

        fn set_model(&mut self, choice: &ModelChoice) -> Result<(), EngineError> {
            let notices: Vec<_> = self
                .harness
                .journal()
                .task_events(self.task)
                .unwrap()
                .into_iter()
                .filter(|event| event.kind == "cache.model_change")
                .collect();
            if choice.model.as_deref() == Some("m2") {
                assert_eq!(notices.len(), 1);
                assert_eq!(
                    notices[0].payload,
                    json!({"engine":"claude","fromModel":"m1","toModel":"m2","estimatedUncachedTokens":3100})
                );
            } else {
                assert!(notices.is_empty());
            }
            Ok(())
        }

        fn resolved_model(&self, choice: &ModelChoice) -> Option<String> {
            match choice.model.as_deref()? {
                "alias" => Some("m1".into()),
                "unknown" => None,
                name => Some(name.into()),
            }
        }

        fn start_turn(&mut self, _: &str) -> Result<(), EngineError> {
            Ok(())
        }

        fn next(&mut self, _: Option<ToolResult>) -> Result<EngineStep, EngineError> {
            Ok(EngineStep::Done)
        }
    }

    if orcharness_kernel_sandbox::testing::backend_or_skip().is_none()
        || orcharness_kernel_python::find_python().is_none()
    {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (harness, repo) = picky_harness(dir.path());
    let mut task = harness.create_task(&repo, "model-preview", "HEAD").unwrap();
    let id = task.id.clone();
    let mut engine = Inspect {
        harness: &harness,
        task: &id,
    };
    let mut models = super::Models {
        id: "claude",
        session: None,
        applied: None,
    };
    let choice = |model: &str| {
        Some(ModelChoice {
            model: Some(model.into()),
            ..Default::default()
        })
    };
    models
        .choose(&harness, &mut task, &mut engine, choice("m1"))
        .unwrap();

    for (parent, cached, written) in [(None, 2300, 800), (Some("aux"), 4000, 2000)] {
        harness
            .record_engine_fact(
                &id,
                "claude",
                "request",
                json!({
                    "parent": parent, "model": "m1", "inputTokens": 9000,
                    "cachedInputTokens": cached, "cacheWriteTokens": written,
                }),
            )
            .unwrap();
    }
    let mut same_model = choice("m1").unwrap();
    same_model.effort = Some("high".into());
    models
        .choose(&harness, &mut task, &mut engine, Some(same_model))
        .unwrap();
    // The same model by its alias, or one the engine cannot resolve: no change is announced.
    for name in ["alias", "unknown"] {
        models
            .choose(&harness, &mut task, &mut engine, choice(name))
            .unwrap();
    }
    models
        .choose(&harness, &mut task, &mut engine, choice("m2"))
        .unwrap();
    models
        .choose(&harness, &mut task, &mut engine, choice("m2"))
        .unwrap();
    harness.close_task(task).unwrap();
}
