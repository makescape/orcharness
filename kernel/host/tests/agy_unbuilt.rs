//! A build without the feature `agy` knows no Antigravity: every call that names an
//! engine refuses `agy`, no listing shows it (an agy instance an agy build saved
//! included), and a fake `agy` that writes a marker is never run: found on the login
//! `PATH` first, then named by `ORCHARNESS_KERNEL_AGY`. On every platform. A binary of its own,
//! as it sets `PATH` for its whole process.
#![cfg(not(feature = "agy"))]
#[cfg(unix)]
#[path = "../../cli/tests/support/executable.rs"]
mod executable_fixture;
use orcharness_kernel_host::rpc::dispatch;
use orcharness_kernel_host::HarnessHost;
use serde_json::{json, Value};
use std::path::Path;

fn pathext_with_cmd(extensions: Option<&str>) -> String {
    let extensions = extensions.unwrap_or(".COM;.EXE;.BAT;.CMD");
    if extensions
        .split(';')
        .any(|ext| ext.eq_ignore_ascii_case(".cmd"))
    {
        extensions.to_owned()
    } else {
        format!("{extensions};.CMD")
    }
}

#[test]
fn the_windows_witness_keeps_higher_priority_executable_extensions() {
    assert_eq!(pathext_with_cmd(None), ".COM;.EXE;.BAT;.CMD");
    assert_eq!(pathext_with_cmd(Some(".EXE;.BAT")), ".EXE;.BAT;.CMD");
    assert_eq!(pathext_with_cmd(Some(".EXE;.cmd")), ".EXE;.cmd");
}

#[test]
fn agy_is_unknown_everywhere_and_never_runs() {
    let dir = tempfile::tempdir().unwrap();
    // The login `PATH` leaves out the process's temporary directory: made a sibling of the
    // fake's folder before anything reads that `PATH`, the fake stays on it wherever the
    // system or `CARGO_TARGET_DIR` puts temporary files.
    let temporary = dir.path().join("tmp");
    std::fs::create_dir(&temporary).unwrap();
    for name in ["TMPDIR", "TMP", "TEMP"] {
        std::env::set_var(name, &temporary);
    }
    assert_eq!(std::env::temp_dir(), temporary);
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    // Both the executable and a symlink to it must write to the same witness, even
    // with an empty PATH. The engines' environment filter can drop variables.
    let marker = bin.join("agy-ran");
    #[cfg(unix)]
    let agy = {
        let agy = bin.join("agy");
        let witness = marker.to_string_lossy().replace('\'', "'\\''");
        executable_fixture::write(
            &agy,
            format!("#!/bin/sh\necho \"$@\" >> '{witness}'\necho 'agy 1.5.16'\n"),
            0o755,
        );
        agy
    };
    #[cfg(windows)]
    let agy = {
        // Found by its extension: the discovery reads `PATHEXT`.
        let extensions = std::env::var("PATHEXT").ok();
        std::env::set_var("PATHEXT", pathext_with_cmd(extensions.as_deref()));
        let agy = bin.join("agy.cmd");
        let witness = marker.to_string_lossy().replace('%', "%%");
        std::fs::write(
            &agy,
            format!("@echo %* >> \"{witness}\"\r\n@echo agy 1.5.16\r\n"),
        )
        .unwrap();
        agy
    };
    // The witness works here (no `noexec` mount, a script that runs): run once, it leaves
    // the marker, removed before the calls.
    #[cfg(unix)]
    let ran = {
        let link = dir.path().join("agy-link");
        std::os::unix::fs::symlink(&agy, &link).unwrap();
        std::process::Command::new(link)
            .env("PATH", "")
            .arg("--version")
            .output()
            .unwrap()
    };
    #[cfg(windows)]
    let ran = std::process::Command::new(&agy)
        .arg("--version")
        .output()
        .unwrap();
    assert!(ran.status.success(), "fake agy failed: {ran:?}");
    assert!(marker.is_file(), "the fake agy left no witness");
    std::fs::remove_file(&marker).unwrap();
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![bin.clone()];
    paths.extend(std::env::split_paths(&path));
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    std::env::remove_var("ORCHARNESS_KERNEL_AGY");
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

    // Discovery on the login `PATH`, as a machine that installed agy: the fake must be on
    // it. Shadowed by an agy the login shell puts first, the marker could not witness that
    // path: that half is skipped with the program in the way, a failure under
    // `ORCHARNESS_KERNEL_CONTRACT_REQUIRED=1`.
    let login = orcharness_kernel_platform::shell_path::login_path();
    let found = orcharness_kernel_platform::shell_path::find_all("agy", &login);
    let same = |a: &Path, b: &Path| {
        orcharness_kernel_platform::canonicalize(a).ok()
            == orcharness_kernel_platform::canonicalize(b).ok()
    };
    assert!(
        found.iter().any(|program| same(program, &agy)),
        "the fake agy is missing from the login PATH: {login:?}"
    );
    if same(&found[0], &agy) {
        every_path(&host, &repo, &data);
    } else {
        orcharness_kernel_sandbox::testing::skip(format_args!(
            "{} comes before the fake agy on the login PATH",
            found[0].display()
        ));
    }
    // Named by its variable, which wins over the `PATH`.
    std::env::set_var("ORCHARNESS_KERNEL_AGY", &agy);
    every_path(&host, &repo, &data);

    assert!(
        !marker.exists(),
        "agy launched: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
}

/// Every call that names agy, and every listing.
fn every_path(host: &HarnessHost, repo: &Path, data: &Path) {
    let call = |method: &str, params: Value| dispatch(host, method, params);

    let unknown = |method: &str, params: Value| {
        let refused = call(method, params).unwrap_err();
        assert!(
            refused.starts_with("engine agy is not plugged into the harness"),
            "{method}: {refused}"
        );
    };
    unknown("harness_models", json!({ "engine": "agy" }));
    unknown(
        "harness_start",
        json!({
            "taskId": "desk-agy-1", "repo": repo, "engine": "agy", "placement": "folder",
            "permissionMode": "auto", "consigne": "hello", "attachments": [],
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
    assert!(!names_agy(&engines), "{engines}");
    let places = call("harness_engine_places", json!({})).unwrap();
    assert!(!names_agy(&places), "{places}");
    let instances = call("harness_provider_instances", json!({})).unwrap();
    assert!(!names_agy(&instances), "{instances}");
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
    assert!(!names_agy(&activity), "{activity}");
}

/// Whether a listing names agy in a field that holds an id, a name or an event kind;
/// never a path, which may hold any folder name.
fn names_agy(listing: &Value) -> bool {
    const FIELDS: [&str; 8] = [
        "id",
        "name",
        "engine",
        "driver",
        "provider",
        "providerName",
        "logo",
        "kind",
    ];
    match listing {
        Value::Array(items) => items.iter().any(names_agy),
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            let named = FIELDS.contains(&key.as_str())
                && value.as_str().is_some_and(|text| {
                    text == "agy"
                        || text.eq_ignore_ascii_case("antigravity")
                        || text.starts_with("engine.agy.")
                });
            named || names_agy(value)
        }),
        _ => false,
    }
}
