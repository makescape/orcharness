//! agy waits behind `engines.agy`: while it is off, no way into the host resolves it,
//! lists it or runs its program; on, the same name resolves. A binary of its own, as it
//! sets `TERMORCHARNESS_FLAGS`, `TERMORCHARNESS_AGY` and `XDG_CONFIG_HOME` for its whole
//! process: the machine's own values never decide the outcome. The fake agy writes a
//! marker file whenever anything runs it: a shell script, so Unix only.
#![cfg(unix)]
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use termorcharness_core::flags::FLAGS_ENV;
use termorcharness_host::engines::EngineChoice;
use termorcharness_host::rpc::dispatch;
use termorcharness_host::HarnessHost;

/// The two tests set the same variables: one at a time.
static MACHINE: Mutex<()> = Mutex::new(());

/// A machine whose only agy is the fake, with a user agent on `agy:default`, and the
/// host opened on it with `flags` in `flags.json` and a limit kept for agy.
struct Machine {
    root: tempfile::TempDir,
    host: HarnessHost,
}

impl Machine {
    fn open(flags: Value) -> Option<Self> {
        termorcharness_sandbox::testing::backend_or_skip()?;
        let root = tempfile::tempdir().unwrap();
        let bin = root.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let agy = bin.join("agy");
        let marker = root.path().join("agy-ran");
        std::fs::write(
            &agy,
            format!("#!/bin/sh\necho \"$*\" >> '{}'\nexit 1\n", marker.display()),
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
        std::env::remove_var(FLAGS_ENV);
        let data = root.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("flags.json"), flags.to_string()).unwrap();
        std::fs::write(
            data.join("engine-limits.json"),
            json!({ "limits": { "agy": 2 } }).to_string(),
        )
        .unwrap();
        let host = HarnessHost::open(data);
        Some(Self { root, host })
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        dispatch(&self.host, method, params)
    }

    fn repo(&self) -> PathBuf {
        let repo = self.root.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        repo
    }

    fn marker(&self) -> PathBuf {
        self.root.path().join("agy-ran")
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

fn start(repo: &Path, method: &str) -> Value {
    json!({
        "taskId": format!("desk-agy-{method}"),
        "repo": repo,
        "engine": "agy",
        "placement": "folder",
        "permissionMode": "ask",
        "consigne": "bonjour",
        "attachments": [],
    })
}

/// Every way into the host with `engines.agy` off: refused as on standby, or answered
/// without agy. Nothing ran agy's program.
#[test]
fn with_its_flag_off_agy_is_out_of_every_path_and_never_runs() {
    let _one = MACHINE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(machine) = Machine::open(json!({})) else {
        return;
    };
    let repo = machine.repo();
    let folder = repo.display().to_string();
    let agy = json!({ "engine": "agy" });
    let resolved: Vec<(&str, Result<Value, String>)> = vec![
        (
            "EngineChoice::parse",
            EngineChoice::parse("agy").map(|_| json!({})),
        ),
        (
            "HarnessHost::engine",
            machine.host.engine("agy").map(|_| json!({})),
        ),
        (
            "harness_models",
            machine.call("harness_models", agy.clone()),
        ),
        (
            "harness_model_catalog",
            machine.call(
                "harness_model_catalog",
                json!({ "engine": "agy", "provider": "agy" }),
            ),
        ),
        (
            "harness_engine_maintenance",
            machine.call(
                "harness_engine_maintenance",
                json!({ "engine": "agy", "refresh": "manual" }),
            ),
        ),
        (
            "harness_engine_update",
            machine.call(
                "harness_engine_update",
                json!({ "engine": "agy", "confirmed": true }),
            ),
        ),
        (
            "harness_engine_accounts",
            machine.call("harness_engine_accounts", agy.clone()),
        ),
        (
            "harness_start",
            machine.call("harness_start", start(&repo, "start")),
        ),
        (
            "harness_prepare",
            machine.call("harness_prepare", start(&repo, "prepare")),
        ),
        (
            "harness_resume",
            machine.call(
                "harness_resume",
                json!({ "taskId": "desk-agy-resume", "engine": "agy", "consigne": "encore",
                        "attachments": [] }),
            ),
        ),
        (
            "harness_set_engine_limit",
            machine.call(
                "harness_set_engine_limit",
                json!({ "engine": "agy", "limit": 3 }),
            ),
        ),
        (
            "harness_provider_instance_add",
            machine.call(
                "harness_provider_instance_add",
                json!({ "driver": "agy", "label": "Essai", "auth": "agent-providers" }),
            ),
        ),
        (
            "harness_catalog",
            machine.call(
                "harness_catalog",
                json!({ "folder": folder, "engine": "agy" }),
            ),
        ),
    ];
    let mut failures = Vec::new();
    for (path, answer) in resolved {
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

    let listed: Vec<(&str, Result<Value, String>)> = vec![
        (
            "harness_engines",
            machine.call("harness_engines", json!({})),
        ),
        (
            "harness_provider_instances",
            machine.call("harness_provider_instances", json!({})),
        ),
        (
            "harness_engine_places",
            machine.call("harness_engine_places", json!({})),
        ),
        (
            "harness_activity",
            machine.call(
                "harness_activity",
                json!({ "sinceMs": 0, "utcOffsetMinutes": 0 }),
            ),
        ),
        (
            "harness_catalog",
            machine
                .call("harness_catalog", json!({ "folder": folder }))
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
    // The engines an unknown name is told: agy is none of them.
    match machine.call("harness_models", json!({ "engine": "nope" })) {
        Err(unknown) if unknown.contains("codex") && !unknown.contains("agy") => {}
        other => failures.push(format!("unknown engine: {other:?}")),
    }
    if machine.marker().exists() {
        let ran = std::fs::read_to_string(machine.marker()).unwrap_or_default();
        failures.push(format!("agy ran: {ran}"));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `engines.agy` on: the same name resolves, the window lists it, and its program is
/// read (the fake ran).
#[test]
fn with_its_flag_on_agy_resolves_and_is_listed() {
    let _one = MACHINE.lock().unwrap_or_else(|p| p.into_inner());
    let Some(machine) = Machine::open(json!({ "engines.agy": true })) else {
        return;
    };
    assert_eq!(machine.host.engine("agy").unwrap().id(), "agy");
    for method in [
        "harness_engines",
        "harness_provider_instances",
        "harness_engine_places",
    ] {
        let answer = machine.call(method, json!({})).unwrap();
        assert!(names_agy(&answer), "{method}: {answer}");
    }
    let unknown = machine
        .call("harness_models", json!({ "engine": "nope" }))
        .unwrap_err();
    assert!(unknown.contains("agy"), "{unknown}");
    // Its program is read: the fake answers nothing usable, but it ran.
    let _ = machine.call(
        "harness_engine_maintenance",
        json!({ "engine": "agy", "refresh": "manual" }),
    );
    assert!(machine.marker().exists(), "agy never ran");
}
