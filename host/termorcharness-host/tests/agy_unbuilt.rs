//! A build without the feature `agy` knows no Antigravity: every call that names an
//! engine refuses `agy`, no listing shows it (an agy instance an agy build saved
//! included), and a fake `agy` on `PATH` (and in `TERMORCHARNESS_AGY`) that writes a marker
//! is never run. On every platform. A binary of its own, as it sets `PATH` for its whole
//! process.
#![cfg(not(feature = "agy"))]
#[cfg(unix)]
#[path = "../../../tests/support/executable.rs"]
mod executable_fixture;
use serde_json::{json, Value};
use termorcharness_host::rpc::dispatch;
use termorcharness_host::HarnessHost;

#[test]
fn agy_is_unknown_everywhere_and_never_runs() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let marker = dir.path().join("agy-ran");
    #[cfg(unix)]
    let agy = {
        let agy = bin.join("agy");
        executable_fixture::write(
            &agy,
            format!(
                "#!/bin/sh\necho \"$@\" >> '{}'\necho 'agy 1.5.16'\n",
                marker.display()
            ),
            0o755,
        );
        agy
    };
    #[cfg(windows)]
    let agy = {
        let agy = bin.join("agy.cmd");
        std::fs::write(
            &agy,
            format!(
                "@echo %* >> \"{}\"\r\n@echo agy 1.5.16\r\n",
                marker.display()
            ),
        )
        .unwrap();
        agy
    };
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    std::env::set_var("TERMORCHARNESS_AGY", &agy);
    let repo = dir.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    // Saved by a build with agy (renamed, so kept in the book), beside an instance of an
    // engine no build of this one knows.
    let data = dir.path().join("data");
    std::fs::create_dir(&data).unwrap();
    std::fs::write(
        data.join("providers.json"),
        json!({ "version": 1, "removed": [], "instances": {
            "agy": { "driver": "agy", "label": "Mon agy", "home": "borrowed", "auth": "agent-providers" },
            "grok-perso": { "driver": "grok", "home": { "managed": "grok" }, "auth": "api-key" },
        } })
        .to_string(),
    )
    .unwrap();
    let host = HarnessHost::open(data.clone());
    let call = |method: &str, params: Value| dispatch(&host, method, params);

    let unknown = |method: &str, params: Value| {
        let refused = call(method, params).unwrap_err();
        assert!(
            refused.starts_with("moteur agy non branché au harness"),
            "{method} : {refused}"
        );
    };
    unknown("harness_models", json!({ "engine": "agy" }));
    unknown(
        "harness_start",
        json!({
            "taskId": "desk-agy-1", "repo": repo, "engine": "agy", "placement": "folder",
            "permissionMode": "ask", "consigne": "bonjour", "attachments": [],
        }),
    );
    unknown(
        "harness_resume",
        json!({ "taskId": "desk-agy-1", "engine": "agy", "consigne": "suite", "attachments": [] }),
    );
    unknown("harness_engine_maintenance", json!({ "engine": "agy" }));
    unknown(
        "harness_engine_maintenance",
        json!({ "engine": "agy", "refresh": "manual" }),
    );
    unknown("harness_engine_install", json!({ "engine": "agy" }));
    unknown("harness_engine_update", json!({ "engine": "agy" }));
    unknown(
        "harness_set_engine_limit",
        json!({ "engine": "agy", "limit": 1 }),
    );
    unknown(
        "harness_catalog",
        json!({ "folder": repo, "engine": "agy" }),
    );
    unknown(
        "harness_model_catalog",
        json!({ "engine": "agy", "provider": "agy" }),
    );

    // The listings: the registry, its places, its provider instances and the activity.
    let engines = call("harness_engines", json!({})).unwrap();
    assert!(!engines.to_string().contains("agy"), "{engines}");
    let places = call("harness_engine_places", json!({})).unwrap();
    assert!(!places.to_string().contains("agy"), "{places}");
    let instances = call("harness_provider_instances", json!({})).unwrap();
    assert!(!instances.to_string().contains("agy"), "{instances}");
    assert!(instances.to_string().contains("grok-perso"), "{instances}");
    let book = std::fs::read_to_string(data.join("providers.json")).unwrap();
    assert!(
        book.contains("Mon agy"),
        "kept for a build with agy: {book}"
    );
    let activity = call(
        "harness_activity",
        json!({ "sinceMs": 0, "utcOffsetMinutes": 0 }),
    )
    .unwrap();
    assert!(!activity.to_string().contains("agy"), "{activity}");

    assert!(
        !marker.exists(),
        "agy lancé : {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}
