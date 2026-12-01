use super::*;
use std::process::Command;

static AGENT: crate::AcpAgent = crate::AcpAgent {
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
    let Some(python) = termorcharness_kernel::find_python() else {
        termorcharness_sandbox::testing::skip("Python indisponible pour le transport scripté");
        return None;
    };
    let mut command = Command::new(python);
    command
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_acp.py"))
        .env("FAKE_TURN", mode)
        .env("FAKE_LOG", dir.join("fake.log"));
    let config = AcpConfig::new(&AGENT, dir);
    let (sender, receiver) = rpc::channel();
    let bridge = Bridge::start(&config.work_dir, config.capabilities, sender.clone()).unwrap();
    let mut process = AgentProcess::spawn(command, sender, receiver).unwrap();
    let init = catalog::initialize(&mut process, &config).unwrap();
    let turn_timeout = Duration::from_secs(5);
    Some(AcpEngine {
        name: format!("termorcharness-{}", config.agent.id),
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
        activity_window: termorcharness_core::engine::ACTIVITY_WINDOW,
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
