//! Going on in a conversation of the machine's own Claude Code
//! (`Engine::adopt_conversation`), against the fake CLI (`tests/fake_claude.py`), directly
//! and through the Agent SDK bridge: no network, no subscription used.
#![cfg(unix)]
use orcharness_kernel_core::conversation::{digest, Owner};
use orcharness_kernel_core::engine::{AdoptedConversation, Engine, ADOPTED_NOTE, RESUMED_NOTE};
use orcharness_kernel_core::permissions::{Decision, StaticApprover};
use orcharness_kernel_core::{Harness, HarnessConfig, NullSink, Task};
use orcharness_kernel_engine_claude::engine::{conversation_account, ClaudeEngine, OTHER_ACCOUNT};
use orcharness_kernel_engine_claude::ClaudeConfig;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const SOURCE: &str = "b5e86387-c62b-4f07-9d59-c199316e9574";

// The fake is configured through the process's environment.
static SERIAL: Mutex<()> = Mutex::new(());

struct Setup {
    dir: tempfile::TempDir,
    config: ClaudeConfig,
    copy: PathBuf,
    harness: Harness,
    task: Task,
    _guard: MutexGuard<'static, ()>,
}

impl Setup {
    /// A task, a signed-in Claude Code, and the copy of a conversation that cost 5 $.
    fn new(name: &str) -> Option<Self> {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        orcharness_kernel_sandbox::testing::backend_or_skip()?;
        let Some(python) = orcharness_kernel_python::find_python() else {
            orcharness_kernel_sandbox::testing::skip("the fake CLI is a Python 3 script");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("FAKE_LOG", dir.path().join("fake.log"));
        std::env::set_var("FAKE_SIGNED_IN", "1");
        std::env::set_var("FAKE_ORG", "org-1");
        std::env::set_var("FAKE_TURN", "tool");
        std::env::remove_var("FAKE_RESUME_FAIL");
        std::env::set_var(
            "FAKE_CLAUDE_VERSION",
            orcharness_kernel_engine_claude::CLAUDE_VERSION,
        );
        let mut config = ClaudeConfig::isolated(dir.path());
        config.program = vec![
            python.into(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fake_claude.py").into(),
        ];
        config.request_timeout = Duration::from_secs(10);
        config.persist_session = true;
        std::fs::create_dir_all(&config.config_dir).unwrap();
        let copy = dir.path().join("copy.jsonl");
        let rows = [
            json!({"type": "user", "sessionId": SOURCE, "message": {"content": "Keep the word APRICOT."}}),
            json!({"type": "cost-state", "sessionId": SOURCE, "totalCostUSD": 5.0}),
        ];
        std::fs::write(&copy, rows.map(|row| format!("{row}\n")).concat()).unwrap();
        let folder = dir.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        let harness = Harness::open(
            HarnessConfig::new(dir.path().join("data")),
            Arc::new(StaticApprover(Decision::Allow)),
            Arc::new(NullSink),
        )
        .unwrap();
        let task = harness.create_task_in_folder(&folder, name).unwrap();
        let setup = Self {
            dir,
            config,
            copy,
            harness,
            task,
            _guard: guard,
        };
        setup.sign_in("person-1");
        Some(setup)
    }

    fn sign_in(&self, account: &str) {
        let profile = json!({"oauthAccount": {"accountUuid": account, "organizationUuid": "org-1",
            "emailAddress": "kevin@example.test"}});
        let file = self.config.config_dir.join(".claude.json");
        std::fs::write(file, profile.to_string()).unwrap();
    }

    fn engine(&self) -> ClaudeEngine {
        let mut engine =
            ClaudeEngine::connect(self.config.clone(), Duration::from_secs(20)).unwrap();
        engine.set_cwd(self.task.worktree.path.clone());
        engine
    }

    fn adopt(&self, engine: &mut ClaudeEngine, session: Option<&str>) -> Result<(), String> {
        let adopted = AdoptedConversation {
            copy: &self.copy,
            session,
            account: &binding("person-1"),
        };
        engine.adopt_conversation(adopted).map_err(|error| error.0)
    }

    fn log(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.dir.path().join("fake.log")).unwrap_or_default();
        text.lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }

    fn logged(&self, key: &str) -> Vec<Value> {
        let log = self.log().into_iter();
        log.filter(|entry| entry.get(key).is_some()).collect()
    }

    fn prompts(&self) -> Vec<String> {
        let received = self.logged("received").into_iter();
        received
            .filter(|entry| entry["received"]["type"] == "user")
            .filter_map(|entry| Some(entry["received"]["message"]["content"].as_str()?.to_owned()))
            .collect()
    }

    /// In cents, each turn's own.
    fn costs(&self) -> Vec<i64> {
        let events = self.harness.journal().task_events(&self.task.id).unwrap();
        let usage = events.iter().filter(|e| e.kind == "engine.claude.usage");
        let cents = |usd: &Value| (usd.as_f64().unwrap() * 100.0).round() as i64;
        usage.map(|e| cents(&e.payload["costUsd"])).collect()
    }
}

fn binding(account: &str) -> String {
    let owner = Owner {
        account: account.into(),
        group: "org-1".into(),
    };
    owner.binding("claude")
}

fn bytes(path: &Path) -> String {
    digest(&std::fs::read(path).unwrap())
}

/// One turn in the conversation, then another engine that loads the session it opened.
fn adopts_then_loads(mut setup: Setup) {
    let before = bytes(&setup.copy);
    let mut first = setup.engine();
    first.set_session_cost(5.0);
    setup.adopt(&mut first, None).unwrap();
    let session = first.runtime_session().unwrap();
    assert_ne!(session, SOURCE);
    setup
        .harness
        .run_turn(&mut setup.task, "Which word?", &mut first)
        .unwrap();
    drop(first);
    let forked = &setup.logged("forked")[0];
    assert_eq!(forked["forked"], json!(setup.copy));
    assert_eq!(forked["session"], json!(session));
    assert_eq!(forked["history"], json!(["Keep the word APRICOT."]));
    assert_eq!(bytes(&setup.copy), before, "the copy is only read");
    assert_eq!(
        setup.prompts(),
        [format!("{ADOPTED_NOTE}\n\nWhich word?")],
        "said once, with the first message"
    );

    let mut second = setup.engine();
    second.set_session_cost(5.01);
    setup.adopt(&mut second, Some(&session)).unwrap();
    assert_eq!(second.runtime_session().as_deref(), Some(session.as_str()));
    setup
        .harness
        .run_turn(&mut setup.task, "And now?", &mut second)
        .unwrap();
    let resumed = &setup.logged("resumed")[0];
    assert_eq!(resumed["resumed"], json!(session));
    let history = resumed["history"].as_array().unwrap();
    assert_eq!(history[0], "Keep the word APRICOT.");
    assert_eq!(history.len(), 2, "its own turn follows the imported one");
    assert_eq!(setup.prompts()[1], format!("{RESUMED_NOTE}\n\nAnd now?"));
    // The 5 $ spent in the user's CLI are not this task's.
    assert_eq!(setup.costs(), [1, 1]);
    assert_eq!(bytes(&setup.copy), before);
}

#[test]
fn a_conversation_goes_on_in_a_session_of_its_own_and_is_loaded_back() {
    let Some(setup) = Setup::new("adopt") else {
        return;
    };
    adopts_then_loads(setup);
}

#[test]
fn the_bridge_forks_the_conversation_as_the_cli_does() {
    let Some(mut setup) = Setup::new("adopt-sdk") else {
        return;
    };
    let bridge = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../claude-sdk/dist/orcharness-kernel-claude-sdk");
    if !orcharness_kernel_engine_claude::sdk::still_speaks(&bridge) {
        orcharness_kernel_sandbox::testing::skip("no SDK bridge of this protocol was built");
        return;
    }
    // The bridge drives one absolute executable.
    let program = setup.config.program.clone();
    let script = setup.dir.path().join("claude");
    let text = format!("#!/bin/sh\nexec {:?} {:?} \"$@\"\n", program[0], program[1]);
    std::fs::write(&script, text).unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    setup.config.program = vec![script.into_os_string()];
    setup.config.sdk_bridge = Some(bridge);
    adopts_then_loads(setup);
}

#[test]
fn another_account_or_none_starts_nothing() {
    let Some(setup) = Setup::new("adopt-other") else {
        return;
    };
    let account = conversation_account(setup.config.clone()).unwrap().unwrap();
    assert_eq!(account.binding("claude"), binding("person-1"));
    for profile in ["person-2", ""] {
        setup.sign_in(profile);
        let mut engine = setup.engine();
        let refused = setup.adopt(&mut engine, None).unwrap_err();
        assert_eq!(refused, OTHER_ACCOUNT, "{profile:?}");
    }
    // A profile left by an earlier sign-in proves nothing: the login says another one.
    setup.sign_in("person-1");
    std::env::set_var("FAKE_ORG", "org-2");
    assert_eq!(conversation_account(setup.config.clone()).unwrap(), None);
    assert!(setup.adopt(&mut setup.engine(), None).is_err());
    assert!(setup.logged("forked").is_empty());
    assert!(setup.prompts().is_empty());
}

#[test]
fn a_conversation_claude_code_does_not_load_is_an_error_not_a_new_session() {
    let Some(setup) = Setup::new("adopt-lost") else {
        return;
    };
    std::env::set_var("FAKE_RESUME_FAIL", "1");
    let refused = setup.adopt(&mut setup.engine(), None).unwrap_err();
    assert!(refused.contains("No conversation found"), "{refused}");
    let lost = "00000000-0000-4000-a000-000000000000";
    let refused = setup.adopt(&mut setup.engine(), Some(lost)).unwrap_err();
    std::env::remove_var("FAKE_RESUME_FAIL");
    assert!(refused.contains("No conversation found"), "{refused}");
    assert!(setup.prompts().is_empty());
}
