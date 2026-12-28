use super::*;
use std::process::Command;

static AGENT: crate::AcpAgent = crate::AcpAgent {
    found: None,
    id: "fake",
    name: "Scripted",
    logo: "",
    program: |_| "python3".into(),
    args: &[],
    agent_name: "fake-acp",
    version: "1.0.0",
    env: crate::no_env,
    loopback: false,
    setup: None,
};

fn scripted(dir: &std::path::Path, mode: &str) -> Option<AcpEngine> {
    scripted_with(dir, mode, &[])
}

/// [`scripted`], with more settings of the fake agent (`FAKE_…`).
fn scripted_with(dir: &std::path::Path, mode: &str, env: &[(&str, &str)]) -> Option<AcpEngine> {
    let Some(python) = orcharness_kernel_python::find_python() else {
        orcharness_kernel_sandbox::testing::skip("Python unavailable for the scripted transport");
        return None;
    };
    let mut command = Command::new(python);
    command
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_acp.py"))
        .env("FAKE_TURN", mode)
        .env("FAKE_LOG", dir.join("fake.log"))
        .envs(env.iter().copied());
    let config = AcpConfig::new(&AGENT, dir);
    let (sender, receiver) = rpc::channel();
    let bridge = Bridge::start(
        &config.work_dir,
        config.capabilities.clone(),
        sender.clone(),
        false,
    )
    .unwrap();
    let mut process = AgentProcess::spawn(command, sender, receiver).unwrap();
    let init = catalog::initialize(&mut process, &config).unwrap();
    let turn_timeout = Duration::from_secs(5);
    Some(AcpEngine {
        name: format!("orcharness-{}", config.agent.id),
        config,
        withheld_env: Vec::new(),
        process: Some(process),
        bridge,
        init,
        cwd: None,
        session: None,
        opened: Vec::new(),
        resumed: false,
        load_tried: false,
        turn_timeout,
        deadline: None,
        activity_window: orcharness_kernel_core::engine::ACTIVITY_WINDOW,
        last_activity: None,
        prompt_accepted: false,
        model_refused: false,
        prompt: None,
        steps: VecDeque::new(),
        waiting: None,
        backlog: VecDeque::new(),
        text: String::new(),
        thought: String::new(),
        message_id: None,
        tracker: Tracker::default(),
        strayed: Default::default(),
        reminders: 0,
        cut_tokens: Default::default(),
        terminals: Terminals::default(),
        context: None,
        session_cost: None,
        turn_cost: None,
        turn_cost_from: 0.0,
        plan: false,
        instructions_sent: false,
        next_tool: 0,
        stopped: None,
        exit: None,
        failed: None,
        refusal: None,
        stop_probe: Default::default(),
        images: Vec::new(),
    })
}

/// State after writing session/prompt and consuming the session metadata. No
/// process is attached: the stop must be seen before another read is attempted.
fn pending_kernel_prompt(dir: &std::path::Path) -> AcpEngine {
    let config = AcpConfig::new(&crate::opencode::OPENCODE, dir);
    let (sender, _receiver) = rpc::channel();
    let bridge =
        Bridge::start(&config.work_dir, config.capabilities.clone(), sender, true).unwrap();
    let turn_timeout = Duration::from_secs(5);
    let mut engine = AcpEngine {
        name: format!("orcharness-{}", config.agent.id),
        config,
        withheld_env: Vec::new(),
        process: None,
        bridge,
        init: Value::Null,
        cwd: None,
        session: None,
        opened: Vec::new(),
        resumed: false,
        load_tried: false,
        turn_timeout,
        deadline: Some(Instant::now() + turn_timeout),
        activity_window: orcharness_kernel_core::engine::ACTIVITY_WINDOW,
        last_activity: None,
        prompt_accepted: false,
        model_refused: false,
        prompt: Some(json!(7)),
        steps: VecDeque::new(),
        waiting: None,
        backlog: VecDeque::new(),
        text: String::new(),
        thought: String::new(),
        message_id: None,
        tracker: Tracker::default(),
        strayed: Default::default(),
        reminders: 0,
        cut_tokens: Default::default(),
        terminals: Terminals::default(),
        context: None,
        session_cost: None,
        turn_cost: None,
        turn_cost_from: 0.0,
        plan: false,
        instructions_sent: false,
        next_tool: 0,
        stopped: None,
        exit: None,
        failed: None,
        refusal: None,
        stop_probe: Default::default(),
        images: Vec::new(),
    };
    engine.adopt("opened", &Value::Null, false);
    engine.opened.clear();
    engine
}

#[test]
fn kernel_prompt_stop_does_not_wait_for_acceptance_or_acknowledge_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = pending_kernel_prompt(dir.path());
    let probe = orcharness_kernel_core::engine::StopProbe::new(|| Some("stop this turn".into()));
    engine.watch_stop(probe.clone());
    let Err(error) = engine.next(None) else {
        panic!("a stopped prompt must not finish successfully");
    };
    assert_eq!(error.0, "stop this turn");
    assert_eq!(probe.take_seen().as_deref(), Some("stop this turn"));
    assert!(probe.take_seen().is_none());
    assert!(!engine.prompt_accepted());
    assert!(engine.confirmed_model_for_turn().is_none());
    assert_eq!(engine.prompt, Some(json!(7)));

    // finish_runtime_turn settles the interrupted inference even without acceptance.
    let receipt = engine.stop_with_usage(&error.0);
    assert!(!receipt.complete && receipt.report.is_empty());
    let exit = engine.exited().unwrap();
    assert!(exit.cap);
    assert_eq!(exit.reason.as_deref(), Some("stop this turn"));
    assert!(engine.prompt.is_none() && engine.turn_deadline().is_none());
    assert_eq!(engine.runtime_session().as_deref(), Some("opened"));
    assert!(!engine.prompt_accepted());
}

#[test]
fn kernel_prompt_stop_does_not_override_an_already_read_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = pending_kernel_prompt(dir.path());
    engine
        .handle_or_stop(Incoming::Line(json!({
            "jsonrpc": "2.0", "id": 7,
            "error": {"code": -32603, "message": "prompt rejected"}
        })))
        .unwrap();
    let probe = orcharness_kernel_core::engine::StopProbe::new(|| Some("too late".into()));
    engine.watch_stop(probe.clone());
    let Err(error) = engine.next(None) else {
        panic!("the provider refused the prompt");
    };
    assert!(error.0.contains("prompt rejected"));
    assert!(probe.take_seen().is_none());
    assert!(!engine.prompt_accepted());
    assert!(engine.prompt.is_none() && engine.turn_deadline().is_none());
}

#[test]
fn kernel_prompt_stop_does_not_replace_a_completed_response_or_lose_usage() {
    let dir = tempfile::tempdir().unwrap();
    let mut engine = pending_kernel_prompt(dir.path());
    engine
        .handle_or_stop(Incoming::Line(json!({
            "jsonrpc": "2.0", "id": 7,
            "result": {
                "stopReason": "end_turn",
                "usage": {"inputTokens": 23, "outputTokens": 4, "totalTokens": 27}
            }
        })))
        .unwrap();
    let probe = orcharness_kernel_core::engine::StopProbe::new(|| Some("too late".into()));
    engine.watch_stop(probe.clone());
    let steps = drain(&mut engine);
    assert!(steps.iter().any(|step| matches!(
        step,
        EngineStep::Usage(tokens) if tokens.len() == 1 && (tokens[0].input, tokens[0].output) == (23, 4)
    )));
    assert!(probe.take_seen().is_none());
    assert!(engine.prompt_accepted());
    assert!(engine.prompt.is_none() && engine.turn_deadline().is_none());
}

#[test]
fn mail_acp_acceptance_waits_for_provider_content_and_resets_each_turn() {
    for mode in ["text", "crash"] {
        let dir = tempfile::tempdir().unwrap();
        let Some(mut engine) = scripted(dir.path(), mode) else {
            return;
        };
        engine.set_cwd(dir.path().to_owned());
        engine.start_turn("Read this mail").unwrap();
        assert!(!engine.prompt_accepted());
        loop {
            match engine.next(None) {
                Ok(EngineStep::Done) | Err(_) => break,
                _ => {}
            }
        }
        assert!(
            engine.prompt_accepted(),
            "valid content before {mode} must count"
        );
        if mode == "text" {
            for reason in ["authentication required", "prompt rejected"] {
                engine.start_turn("Next prompt").unwrap();
                assert!(!engine.prompt_accepted());
                let id = engine.prompt.clone().unwrap();
                engine
                    .handle_or_stop(Incoming::Line(json!({
                        "jsonrpc":"2.0", "id":id, "error":{"code":-32000,"message":reason}
                    })))
                    .unwrap();
                assert!(!engine.prompt_accepted(), "{reason} acknowledged mail");
                assert!(engine.next(None).is_err());
            }
        }
    }
}

#[test]
fn opencode_explains_a_free_limit_rejection_without_claiming_the_quota_is_exhausted() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "text") else {
        return;
    };
    engine.set_cwd(dir.path().to_owned());
    for (agent, kind, expected) in [
        (&AGENT, "provider.free-limit", false),
        (&crate::opencode::OPENCODE, "provider.rate-limit", false),
        (&crate::opencode::OPENCODE, "provider.free-limit", true),
    ] {
        engine.config.agent = agent;
        engine.start_turn("Reply with a marker").unwrap();
        let id = engine.prompt.clone().unwrap();
        engine
            .handle_or_stop(Incoming::Line(json!({
                "id": id,
                "error": {
                    "code": -32603,
                    "message": "Free usage limit reached.",
                    "data": {"service": "session", "errorName": kind, "status": 429}
                }
            })))
            .unwrap();
        let error = loop {
            match engine.next(None) {
                Ok(EngineStep::Event { .. }) => continue,
                Err(error) => break error.0,
                other => panic!("expected a prompt error, got {other:?}"),
            }
        };
        assert!(error.starts_with("session/prompt: Free usage limit reached."));
        assert_eq!(error.contains("no compatible read"), expected, "{error}");
        assert!(!engine.prompt_accepted());
    }
}

/// Every step of the running turn, until it ends.
fn drain(engine: &mut AcpEngine) -> Vec<EngineStep> {
    let mut steps = Vec::new();
    loop {
        match engine.next(None).unwrap() {
            EngineStep::Done => return steps,
            step => steps.push(step),
        }
    }
}

#[test]
fn an_agent_that_takes_images_gets_them_after_the_text_and_the_journal_their_references() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted_with(dir.path(), "text", &[("FAKE_IMAGES", "1")]) else {
        return;
    };
    engine.set_cwd(dir.path().to_owned());
    let image = ToolImage::check(crate::bridge::result_tests::png(), "capture.png").unwrap();
    engine.attach_images(vec![image.clone()]).unwrap();
    engine.start_turn("Look").unwrap();
    let steps = drain(&mut engine);
    let journaled = steps
        .iter()
        .find_map(|step| match step {
            EngineStep::Event { kind, payload } if kind == "user_images" => Some(payload),
            _ => None,
        })
        .expect("user_images journaled");
    assert_eq!(journaled["images"][0]["sha256"], json!(image.sha256));
    assert!(!journaled.to_string().contains(&image.base64()));
    let log = std::fs::read_to_string(dir.path().join("fake.log")).unwrap();
    let prompt = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|entry| entry["received"] == "session/prompt")
        .expect("session/prompt")["params"]["prompt"]
        .clone();
    let blocks = prompt.as_array().unwrap();
    assert_eq!(
        blocks[blocks.len() - 2],
        json!({ "type": "text", "text": "Look" })
    );
    assert_eq!(
        blocks[blocks.len() - 1],
        json!({ "type": "image", "mimeType": "image/png", "data": image.base64() })
    );
    // Sent once: the next prompt has none.
    engine.start_turn("Again").unwrap();
    drain(&mut engine);
    let log = std::fs::read_to_string(dir.path().join("fake.log")).unwrap();
    let images = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .filter(|entry| entry["received"] == "session/prompt")
        .flat_map(|entry| entry["params"]["prompt"].as_array().cloned().unwrap())
        .filter(|block| block["type"] == "image")
        .count();
    assert_eq!(images, 1);
}

#[test]
fn an_agent_that_does_not_take_images_refuses_them_before_anything_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let Some(mut engine) = scripted(dir.path(), "text") else {
        return;
    };
    let image = ToolImage::check(crate::bridge::result_tests::png(), "capture.png").unwrap();
    let error = engine.attach_images(vec![image]).unwrap_err();
    assert_eq!(
        error.0,
        "Scripted takes no image attached to a message (its initialize does not announce \
         promptCapabilities.image)"
    );
    engine.attach_images(Vec::new()).unwrap();
    let log = std::fs::read_to_string(dir.path().join("fake.log")).unwrap_or_default();
    assert!(!log.contains("session/prompt"));
}
