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
