//! Contract of the native ACP driver (`docs/agents/acp-native-agents.md`) against a scripted
//! agent, on every platform: cards before acting, `allow_once` never always, refusals, tool
//! facts, unasked edits, the process tree, and the agent's identity.
use orcharness_kernel_core::engine::{Engine, EngineStep, ModelChoice, ToolResult};
use orcharness_kernel_core::permissions::PermissionMode;
use orcharness_kernel_engine_acp::native::agy::{AGY, AGY_VERSION};
use orcharness_kernel_engine_acp::native::{self, NativeAcpEngine};
use orcharness_kernel_engine_acp::{no_env, AcpAgent, AcpConfig};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

static AGENT: AcpAgent = AcpAgent {
    found: None,
    id: "fake-native",
    name: "Native agent",
    logo: "",
    program: |_| "python".into(),
    args: &[],
    agent_name: "fake-native",
    version: "1.0.0",
    env: no_env,
    loopback: false,
    setup: None,
};

struct Run {
    _dir: tempfile::TempDir,
    data: PathBuf,
    task: PathBuf,
    log: PathBuf,
}

impl Run {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let task = dir.path().join("task");
        std::fs::create_dir_all(&task).unwrap();
        let log = dir.path().join("agent.log");
        Self {
            data,
            task,
            log,
            _dir: dir,
        }
    }

    fn config(&self, settings: &[String]) -> AcpConfig {
        let python =
            orcharness_kernel_python::find_python().expect("python for the scripted agent");
        let mut config = AcpConfig::new(&AGENT, &self.data);
        config.program = vec![
            python.into_os_string(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_native_acp.py").into(),
            format!("FAKE_LOG={}", self.log.display()).into(),
        ];
        config
            .program
            .extend(settings.iter().map(|setting| setting.into()));
        config
    }

    fn engine(&self, turn: &str) -> NativeAcpEngine {
        let config = self.config(&[format!("FAKE_TURN={turn}")]);
        let mut engine = NativeAcpEngine::connect(config, None, Duration::from_secs(30)).unwrap();
        engine.set_cwd(self.task.clone());
        engine
    }

    /// What the agent got back from orcharness for its requests.
    fn answers(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|entry| entry.get("asked").is_some())
            .collect()
    }
}

/// Runs one turn, answering each card with `allow`; the steps it saw, or its error.
fn turn(engine: &mut NativeAcpEngine, allow: bool) -> (Vec<EngineStep>, Option<String>) {
    engine.start_turn("go").unwrap();
    let mut steps = Vec::new();
    let mut last = None;
    loop {
        match engine.next(last.take()) {
            Ok(EngineStep::Done) => return (steps, None),
            Ok(step) => {
                if let EngineStep::NativePermission { id, .. } = &step {
                    last = Some(if allow {
                        ToolResult::Completed {
                            id: id.clone(),
                            output: json!({ "allowed": true }),
                            images: Vec::new(),
                        }
                    } else {
                        ToolResult::Denied {
                            id: id.clone(),
                            reason: "refused".into(),
                        }
                    });
                }
                steps.push(step);
            }
            Err(error) => return (steps, Some(error.0)),
        }
    }
}

fn said(steps: &[EngineStep]) -> String {
    steps
        .iter()
        .filter_map(|step| match step {
            EngineStep::Say { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[cfg(target_os = "linux")]
#[test]
fn agy_keeps_its_linux_profile_environment_and_safe_node_options() {
    const TEST: &str = "agy_keeps_its_linux_profile_environment_and_safe_node_options";
    const DBUS: &str = "unix:path=/tmp/orcharness-test-dbus";
    const RUNTIME: &str = "/tmp/orcharness-test-runtime";
    if std::env::var("DBUS_SESSION_BUS_ADDRESS").as_deref() != Ok(DBUS) {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST])
            .env("DBUS_SESSION_BUS_ADDRESS", DBUS)
            .env("XDG_RUNTIME_DIR", RUNTIME)
            .env("NODE_OPTIONS", "--use-system-ca")
            .env("NODE_EXTRA_CA_CERTS", "/tmp/orcharness-test-ca.pem")
            .env("NODE_PATH", "/tmp/orcharness-test-modules")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }

    use orcharness_kernel_engine_acp::native::agy::AGY;
    let run = Run::new();
    let mut config = run.config(&[
        format!("FAKE_NAME={}", AGY.agent_name),
        format!("FAKE_VERSION={}", AGY.version),
    ]);
    config.agent = &AGY;
    config.accepted_versions = vec![AGY.version.to_owned()];
    let script = format!(
        r#"
        test "${{DBUS_SESSION_BUS_ADDRESS:-}}" = '{DBUS}' &&
        test "${{XDG_RUNTIME_DIR:-}}" = '{RUNTIME}' &&
        test "${{NODE_OPTIONS:-}}" = '--use-system-ca' &&
        test "${{NODE_EXTRA_CA_CERTS:-}}" = '/tmp/orcharness-test-ca.pem' &&
        test -z "${{NODE_PATH+x}}" || exit 1
        exec "$@"
        "#
    );
    config.program.splice(
        ..0,
        ["/bin/sh".into(), "-c".into(), script.into(), "agy".into()],
    );
    let engine = NativeAcpEngine::connect(config, None, Duration::from_secs(30)).unwrap();
    let withheld = engine.withheld_env();
    assert!(withheld.iter().any(|name| name == "NODE_PATH"));
    assert!(!withheld.iter().any(|name| name == "NODE_OPTIONS"));
}

#[test]
fn an_allowed_card_lets_the_agent_act_once_never_always() {
    let run = Run::new();
    let mut engine = run.engine("edit");
    assert!(engine.uses_native_tools() && !engine.takes_rules());
    let (steps, error) = turn(&mut engine, true);
    assert_eq!(error, None);
    let card = steps
        .iter()
        .find_map(|step| match step {
            EngineStep::NativePermission {
                name, input, exit, ..
            } => Some((name.clone(), input.clone(), *exit)),
            _ => None,
        })
        .expect("a card");
    assert_eq!(card.0, "fake-native.edit");
    assert_eq!(
        card.1["resources"],
        json!([run.task.join("a.txt").display().to_string()])
    );
    assert!(!card.2);
    assert_eq!(said(&steps), "Written.");
    assert_eq!(
        std::fs::read_to_string(run.task.join("a.txt")).unwrap(),
        "hello"
    );
    let answers = run.answers();
    assert_eq!(
        answers[0]["answer"]["result"]["outcome"]["optionId"],
        "once"
    );
    assert!(steps.iter().any(|s| matches!(s, EngineStep::Usage(_))));
    assert!(steps.iter().any(|s| matches!(
        s,
        EngineStep::NativeTool { tool, .. } if tool.id == "c1"
    )));
}

#[test]
fn a_rejected_card_leaves_nothing_written() {
    let run = Run::new();
    let mut engine = run.engine("edit");
    let (steps, error) = turn(&mut engine, false);
    assert_eq!(error, None);
    assert_eq!(said(&steps), "Refused.");
    assert!(!run.task.join("a.txt").exists());
    assert_eq!(
        run.answers()[0]["answer"]["result"]["outcome"]["optionId"],
        "no"
    );
}

#[test]
fn an_edit_it_did_not_ask_for_stops_the_session() {
    let run = Run::new();
    let mut engine = run.engine("unasked");
    let (_, error) = turn(&mut engine, true);
    let error = error.expect("stopped");
    assert!(error.contains("without asking for permission"), "{error}");
    assert!(engine.execution_confirmed_stopped());
    assert!(engine.start_turn("again").is_err());
}

#[test]
fn a_request_without_a_reject_option_is_refused_without_a_card() {
    let run = Run::new();
    let mut engine = run.engine("noreject");
    let (steps, error) = turn(&mut engine, true);
    assert_eq!(error, None);
    assert!(!steps
        .iter()
        .any(|s| matches!(s, EngineStep::NativePermission { .. })));
    assert!(run.answers()[0]["answer"]["error"].is_object());
}

#[test]
fn it_gets_neither_files_nor_terminals_of_orcharness() {
    let run = Run::new();
    let mut engine = run.engine("fs");
    let (_, error) = turn(&mut engine, true);
    assert_eq!(error, None);
    assert_eq!(run.answers()[0]["answer"]["error"]["code"], -32601);
    let log = std::fs::read_to_string(&run.log).unwrap();
    let init: Value = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|e| e["got"]["method"] == "initialize")
        .unwrap();
    assert_eq!(init["got"]["params"]["clientCapabilities"], json!({}));
    let new: Value = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|e| e["got"]["method"] == "session/new")
        .unwrap();
    assert_eq!(new["got"]["params"]["mcpServers"], json!([]));
}

#[test]
fn an_unasked_read_is_reported_for_taint_without_stopping() {
    let run = Run::new();
    let mut engine = run.engine("read");
    let (steps, error) = turn(&mut engine, true);
    assert_eq!(error, None);
    let facts = steps
        .iter()
        .find_map(|step| match step {
            EngineStep::NativeTool { tool, .. } => Some(tool.clone()),
            _ => None,
        })
        .expect("tool facts");
    assert_eq!(facts.paths, [run.task.join(".env").display().to_string()]);
    assert!(facts.called && !facts.exit);
}

#[test]
fn only_auto_runs_and_the_models_come_from_the_session() {
    let run = Run::new();
    let mut engine = run.engine("edit");
    assert!(engine.set_mode(PermissionMode::Full).is_err());
    assert!(engine.set_mode(PermissionMode::Plan).is_err());
    engine.set_mode(PermissionMode::Auto).unwrap();
    let models = native::models(&run.config(&[])).unwrap();
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, ["fast", "deep"]);
    assert!(models.iter().all(|m| m.modes == [PermissionMode::Auto]));
    engine
        .set_model(&ModelChoice {
            model: Some("deep".into()),
            ..Default::default()
        })
        .unwrap();
    let (_, error) = turn(&mut engine, true);
    assert_eq!(error, None);
}

#[test]
fn another_agent_or_version_is_refused() {
    let run = Run::new();
    for setting in ["FAKE_NAME=other", "FAKE_VERSION=9.9.9"] {
        let config = run.config(&[setting.into()]);
        let error = NativeAcpEngine::connect(config, None, Duration::from_secs(30))
            .err()
            .expect("refused");
        assert!(error.0.contains("refused"), "{}", error.0);
    }
}

#[test]
fn a_missing_sign_in_says_where_to_sign_in() {
    let run = Run::new();
    let mut engine = run.engine("login");
    let (_, error) = turn(&mut engine, true);
    let error = error.expect("failed");
    assert!(error.contains("run it once in a terminal"), "{error}");
}

fn alive(pid: u32) -> bool {
    if cfg!(windows) {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&pid.to_string())
    } else {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    }
}

fn wait_for(path: &Path) -> String {
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if !text.is_empty() {
                return text;
            }
        }
        assert!(Instant::now() < until, "{} never written", path.display());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_stop_kills_what_its_own_tools_started() {
    let run = Run::new();
    let child = run.task.join("child.pid");
    let config = run.config(&[
        "FAKE_TURN=hold".into(),
        format!("FAKE_CHILD={}", child.display()),
    ]);
    let mut engine = NativeAcpEngine::connect(config, None, Duration::from_secs(30)).unwrap();
    engine.set_cwd(run.task.clone());
    engine.start_turn("go").unwrap();
    let pid: u32 = wait_for(&child).trim().parse().unwrap();
    assert!(alive(pid));
    assert!(!engine.execution_confirmed_stopped());
    engine.abandon_turn("budget spent");
    assert!(engine.execution_confirmed_stopped());
    let until = Instant::now() + Duration::from_secs(10);
    while alive(pid) {
        assert!(Instant::now() < until, "child {pid} survived the stop");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(engine.exited().is_some());
}

/// A 1x1 PNG, as a user joins it.
fn capture() -> orcharness_kernel_core::image::ToolImage {
    let png = orcharness_kernel_core::image::decode_base64(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==",
    )
    .unwrap();
    orcharness_kernel_core::image::ToolImage::check(png, "capture.png").unwrap()
}

#[test]
fn an_agent_that_takes_images_gets_them_after_the_text() {
    let run = Run::new();
    let config = run.config(&["FAKE_TURN=reply".into(), "FAKE_IMAGES=1".into()]);
    let mut engine = NativeAcpEngine::connect(config, None, Duration::from_secs(30)).unwrap();
    engine.set_cwd(run.task.clone());
    let image = capture();
    engine.attach_images(vec![image.clone()]).unwrap();
    let (steps, error) = turn(&mut engine, true);
    assert_eq!(error, None);
    assert!(steps.iter().any(
        |step| matches!(step, EngineStep::Event { kind, payload } if kind == "user_images"
            && payload["images"][0]["sha256"] == image.sha256.as_str())
    ));
    let prompt = std::fs::read_to_string(&run.log)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|entry| entry["got"]["method"] == "session/prompt")
        .expect("session/prompt")["got"]["params"]["prompt"]
        .clone();
    let blocks = prompt.as_array().unwrap();
    assert_eq!(
        blocks[blocks.len() - 2],
        json!({ "type": "text", "text": "go" })
    );
    assert_eq!(
        blocks[blocks.len() - 1],
        json!({ "type": "image", "mimeType": "image/png", "data": image.base64() })
    );
}

#[test]
fn an_agent_that_does_not_take_images_refuses_them_naming_the_capability() {
    let run = Run::new();
    let mut engine = run.engine("reply");
    let error = engine.attach_images(vec![capture()]).unwrap_err();
    assert_eq!(
        error.0,
        "Native agent takes no image attached to a message (its initialize does not announce \
         promptCapabilities.image)"
    );
    engine.attach_images(Vec::new()).unwrap();
}

/// The candidate program (`ORCHARNESS_KERNEL_AGY`, which `validate-engine agy` sets) answers
/// `initialize` as Antigravity, in the version under test
/// (`ORCHARNESS_KERNEL_AGY_CONTRACT_VERSION`, else `AGY_VERSION`). No account needed. Without a
/// candidate it is skipped, failed under `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`.
#[test]
fn the_candidate_answers_initialize_as_agy() {
    let Some(program) = std::env::var_os("ORCHARNESS_KERNEL_AGY") else {
        orcharness_kernel_sandbox::testing::skip(
            "ORCHARNESS_KERNEL_AGY missing: give the agy program to validate",
        );
        return;
    };
    let version = std::env::var("ORCHARNESS_KERNEL_AGY_CONTRACT_VERSION")
        .unwrap_or_else(|_| AGY_VERSION.into());
    let dir = tempfile::tempdir().unwrap();
    let config = AcpConfig::new(&AGY, dir.path()).with_program(program, vec![version]);
    if let Err(refused) = NativeAcpEngine::connect(config, None, Duration::from_secs(60)) {
        panic!("{}", refused.0);
    }
}
