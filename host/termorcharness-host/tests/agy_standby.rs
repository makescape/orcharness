//! agy waits behind `engines.agy`: while it is off, no way into the host lists it or
//! runs its program, whatever produced the choice; on, a session starts on it. A binary of
//! its own, as it sets `TERMORCHARNESS_FLAGS`, `TERMORCHARNESS_AGY`, `XDG_CONFIG_HOME` and the
//! network switches for its whole process: the machine's own values never decide the
//! outcome, and nothing is downloaded. The fake agy (a shell script, so Unix only) writes a
//! marker whenever anything runs it, answers `--version`, then plays the scripted native ACP
//! agent of `termorcharness-engine-acp`.
#![cfg(unix)]
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use termorcharness_core::flags::FLAGS_ENV;
use termorcharness_core::permissions::PermissionMode;
use termorcharness_host::attachments::Turn;
use termorcharness_host::engines::{AccountId, EngineChoice};
use termorcharness_host::providers::InstanceId;
use termorcharness_host::rpc::dispatch;
use termorcharness_host::workspace::Placement;
use termorcharness_host::HarnessHost;

/// The tests set the same variables: one at a time.
static MACHINE: Mutex<()> = Mutex::new(());

/// What `initialize` reports and `agy --version` prints: the version the entry runs.
const VERSION: &str = "1.5.16";

/// A machine whose only agy is the fake, with a user agent on `agy:default` and a limit
/// kept for agy; its data directory outlives a host, so one can be reopened on it.
struct Machine {
    root: tempfile::TempDir,
}

impl Machine {
    fn new() -> Option<Self> {
        termorcharness_sandbox::testing::backend_or_skip()?;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agy = bin.join("agy");
        let fake = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../crates/termorcharness-engine-acp/tests/fake_native_acp.py"
        );
        std::fs::write(
            &agy,
            format!(
                "#!/bin/sh\necho \"$*\" >> '{marker}'\n\
                 if [ \"$1\" = --version ]; then echo {VERSION}; exit 0; fi\n\
                 FAKE_NAME='Antigravity ACP Server' FAKE_VERSION={VERSION} FAKE_TURN=read \
                 exec /usr/bin/env python3 '{fake}' \"$@\"\n",
                marker = root.path().join("agy-ran").display(),
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&agy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let agents = root.path().join("config/termorcharness/agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(
            agents.join("agy-helper.md"),
            "---\nname: agy-helper\ndescription: Helps on agy.\nmodel: agy:default\n---\nHelp.\n",
        )
        .unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![bin.clone()];
        dirs.extend(std::env::split_paths(&path));
        std::env::set_var("PATH", std::env::join_paths(dirs).unwrap());
        std::env::set_var("TERMORCHARNESS_AGY", &agy);
        std::env::set_var("XDG_CONFIG_HOME", root.path().join("config"));
        std::env::set_var("TERMORCHARNESS_COMPAT_URL", "off");
        std::env::set_var("TERMORCHARNESS_MODEL_CATALOG", "off");
        std::env::remove_var(FLAGS_ENV);
        let machine = Self { root };
        std::fs::create_dir_all(machine.data()).unwrap();
        std::fs::write(
            machine.data().join("engine-limits.json"),
            json!({ "limits": { "agy": 2 } }).to_string(),
        )
        .unwrap();
        std::fs::create_dir_all(machine.repo()).unwrap();
        Some(machine)
    }

    fn data(&self) -> PathBuf {
        self.root.path().join("data")
    }

    fn repo(&self) -> PathBuf {
        self.root.path().join("repo")
    }

    fn marker(&self) -> PathBuf {
        self.root.path().join("agy-ran")
    }

    /// A host opened with `flags` in `flags.json`.
    fn open(&self, flags: Value) -> HarnessHost {
        std::fs::write(self.data().join("flags.json"), flags.to_string()).unwrap();
        HarnessHost::open(self.data())
    }

    fn ran(&self) -> Option<String> {
        std::fs::read_to_string(self.marker()).ok()
    }
}

/// An answer that names agy: an `id`, `driver`, `engine` or `provider` field equal to it,
/// anywhere in it.
fn names_agy(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, value)| {
            (["id", "driver", "engine", "provider"].contains(&key.as_str()) && value == "agy")
                || names_agy(value)
        }),
        Value::Array(items) => items.iter().any(names_agy),
        _ => false,
    }
}

fn start_call(repo: &Path, task: &str) -> Value {
    json!({
        "taskId": task,
        "repo": repo,
        "engine": "agy",
        "placement": "folder",
        "permissionMode": "ask",
        "consigne": "bonjour",
        "attachments": [],
    })
}

fn turn() -> Turn {
    Turn {
        runtime: None,
        review: None,
        request_review: false,
        consigne: "bonjour".into(),
        attachments: Vec::new(),
        model: None,
        permission_mode: None,
    }
}

/// The refusal of a closed gate: on standby, how to open it on the machine.
fn standby(path: &str, answer: Result<Value, String>, failures: &mut Vec<String>) {
    match answer {
        Ok(answer) => failures.push(format!("{path} resolved agy: {answer}")),
        Err(refused) => {
            let told = ["moteur agy en attente", "engines.agy", "relance"]
                .iter()
                .all(|said| refused.contains(said));
            if !told || refused.contains("Réglages") {
                failures.push(format!("{path} refused without the standby: {refused}"));
            }
        }
    }
}

/// Answers that list engines, instances or agents: none names agy.
fn unlisted(host: &HarnessHost, folder: &str, failures: &mut Vec<String>) {
    let listed: Vec<(&str, Result<Value, String>)> = vec![
        (
            "harness_engines",
            dispatch(host, "harness_engines", json!({})),
        ),
        (
            "harness_provider_instances",
            dispatch(host, "harness_provider_instances", json!({})),
        ),
        (
            "harness_engine_places",
            dispatch(host, "harness_engine_places", json!({})),
        ),
        (
            "harness_activity",
            dispatch(
                host,
                "harness_activity",
                json!({ "sinceMs": 0, "utcOffsetMinutes": 0 }),
            ),
        ),
        (
            "harness_catalog",
            dispatch(host, "harness_catalog", json!({ "folder": folder }))
                .map(|catalog| catalog["agents"].clone()),
        ),
    ];
    for (path, answer) in listed {
        match answer {
            Ok(answer) if names_agy(&answer) => {
                failures.push(format!("{path} lists agy: {answer}"))
            }
            Ok(_) => {}
            Err(error) => failures.push(format!("{path} failed: {error}")),
        }
    }
}

/// Every way into a host with `engines.agy` off, by RPC name and by a Rust client holding
/// `EngineChoice::parse("agy")` (or a choice another host gave): refused as on standby, or
/// answered without agy. Nothing ran agy's program.
#[test]
fn with_its_flag_off_agy_is_out_of_every_path_and_never_runs() {
    let _one = MACHINE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(machine) = Machine::new() else {
        return;
    };
    let host = machine.open(json!({}));
    let repo = machine.repo();
    let folder = repo.display().to_string();
    let mut failures = Vec::new();

    let agy = json!({ "engine": "agy" });
    let calls: Vec<(&str, Value)> = vec![
        ("harness_models", agy.clone()),
        (
            "harness_model_catalog",
            json!({ "engine": "agy", "provider": "agy" }),
        ),
        (
            "harness_engine_maintenance",
            json!({ "engine": "agy", "refresh": "manual" }),
        ),
        (
            "harness_engine_update",
            json!({ "engine": "agy", "confirmed": true }),
        ),
        ("harness_engine_accounts", agy.clone()),
        ("harness_start", start_call(&repo, "desk-agy-start")),
        ("harness_prepare", start_call(&repo, "desk-agy-prepare")),
        (
            "harness_resume",
            json!({ "taskId": "desk-agy-resume", "engine": "agy", "consigne": "encore",
                    "attachments": [] }),
        ),
        (
            "harness_set_engine_limit",
            json!({ "engine": "agy", "limit": 3 }),
        ),
        (
            "harness_provider_instance_add",
            json!({ "driver": "agy", "label": "Essai", "auth": "agent-providers" }),
        ),
        (
            "harness_catalog",
            json!({ "folder": folder, "engine": "agy" }),
        ),
        (
            "harness_account",
            json!({ "provider": "agy", "account": "default" }),
        ),
    ];
    for (method, params) in calls {
        standby(method, dispatch(&host, method, params), &mut failures);
    }

    // A Rust client: the choice parses (validate-engine needs it), the host refuses it.
    let choice = EngineChoice::parse("agy").unwrap();
    let account = AccountId::default();
    let instance = InstanceId::parse("agy").unwrap();
    let direct: Vec<(&str, Result<Value, String>)> = vec![
        ("models", host.models(choice, &account).map(|_| json!({}))),
        (
            "instance_models",
            host.instance_models(choice, &instance).map(|_| json!({})),
        ),
        (
            "bind_instance",
            host.bind_instance(choice, Some(&instance), &account)
                .map(|_| json!({})),
        ),
        (
            "model_catalog",
            host.model_catalog(choice, "agy").map(|_| json!({})),
        ),
        (
            "engine_maintenance",
            host.engine_maintenance(choice).map(|_| json!({})),
        ),
        (
            "engine_update_view",
            host.engine_update_view(choice, None, None)
                .map(|_| json!({})),
        ),
        (
            "start_engine_update",
            host.start_engine_update(choice, true).map(|_| json!({})),
        ),
        (
            "update_engine_at",
            host.update_engine_at(choice, Path::new("/nowhere/agy"), true)
                .map(|_| json!({})),
        ),
        (
            "remove_engine_runtime",
            host.remove_engine_runtime(choice).map(|_| json!({})),
        ),
        (
            "install_engine",
            host.install_engine(choice, |_, _| {}).map(|_| json!({})),
        ),
        (
            "engine_login_terminal",
            host.engine_login_terminal(choice).map(|_| json!({})),
        ),
        (
            "engine_accounts",
            host.engine_accounts(choice).map(|_| json!({})),
        ),
        (
            "set_engine_limit",
            host.set_engine_limit(choice, Some(3)).map(|_| json!({})),
        ),
        (
            "catalog",
            host.catalog(&repo, Some(choice)).map(|_| json!({})),
        ),
        (
            "start",
            host.start(
                "desk-agy-direct".into(),
                &repo,
                choice,
                AccountId::default(),
                None,
                Placement::Folder,
                PermissionMode::Ask,
                turn(),
                false,
            )
            .map(|_| json!({})),
        ),
        (
            "prepare",
            host.prepare(
                "desk-agy-prepared".into(),
                &repo,
                choice,
                AccountId::default(),
                None,
                Placement::Folder,
                PermissionMode::Ask,
                false,
                None,
                None,
                None,
                None,
            )
            .map(|_| json!({})),
        ),
        (
            "resume",
            host.resume("desk-agy-resume".into(), choice, None, None, turn(), false)
                .map(|_| json!({})),
        ),
    ];
    for (path, answer) in direct {
        standby(path, answer, &mut failures);
    }

    unlisted(&host, &folder, &mut failures);
    // The engines an unknown name is told: agy is none of them.
    match dispatch(&host, "harness_models", json!({ "engine": "nope" })) {
        Err(unknown) if unknown.contains("codex") && !unknown.contains("agy") => {}
        other => failures.push(format!("unknown engine: {other:?}")),
    }
    if let Some(ran) = machine.ran() {
        failures.push(format!("agy ran: {ran}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Waits for the first of `kinds` in the task's journal.
fn first_of(host: &HarnessHost, task: &str, kinds: &[&str]) -> Option<String> {
    let kinds: Vec<String> = kinds.iter().map(|kind| (*kind).to_owned()).collect();
    let until = Instant::now() + Duration::from_secs(60);
    while Instant::now() < until {
        let events = host.journal_of_kinds(task, &kinds, 10).unwrap();
        if let Some(event) = events.last() {
            return Some(event.kind.clone());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

/// `engines.agy` on: a session starts on the fake agy (`initialize` checked against its
/// `--version`), its catalog opens a session (`session/new`), the window lists it. Then,
/// the same machine reopened with the flag off: its renamed instance, its limit and its
/// old turns stay out of every list, and nothing runs it.
#[test]
fn with_its_flag_on_agy_starts_and_once_off_again_it_is_hidden() {
    let _one = MACHINE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(machine) = Machine::new() else {
        return;
    };
    let repo = machine.repo();
    let folder = repo.display().to_string();
    {
        let host = machine.open(json!({ "engines.agy": true }));
        let started = dispatch(&host, "harness_start", start_call(&repo, "desk-agy-on"));
        assert_eq!(started.unwrap()["engine"], "agy");
        assert_eq!(
            first_of(
                &host,
                "desk-agy-on",
                &["session.engine_ready", "session.start_failed"]
            )
            .as_deref(),
            Some("session.engine_ready"),
            "{:?}",
            host.transcript("desk-agy-on")
        );
        let models = dispatch(&host, "harness_models", json!({ "engine": "agy" }));
        assert!(models.is_ok(), "initialize and session/new: {models:?}");
        for method in [
            "harness_engines",
            "harness_provider_instances",
            "harness_engine_places",
        ] {
            let answer = dispatch(&host, method, json!({})).unwrap();
            assert!(names_agy(&answer), "{method}: {answer}");
        }
        dispatch(
            &host,
            "harness_provider_instance_update",
            json!({ "instance": "agy", "label": "Mon agy" }),
        )
        .unwrap();
        dispatch(&host, "harness_close", json!({ "taskId": "desk-agy-on" })).unwrap();
    }
    assert!(machine.ran().is_some(), "agy never ran");
    std::fs::remove_file(machine.marker()).unwrap();

    let host = machine.open(json!({}));
    let mut failures = Vec::new();
    unlisted(&host, &folder, &mut failures);
    standby(
        "harness_resume",
        dispatch(
            &host,
            "harness_resume",
            json!({ "taskId": "desk-agy-on", "engine": "agy", "consigne": "encore",
                    "attachments": [] }),
        ),
        &mut failures,
    );
    if let Some(ran) = machine.ran() {
        failures.push(format!("agy ran: {ran}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
