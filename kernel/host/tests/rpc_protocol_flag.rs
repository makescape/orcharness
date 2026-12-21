//! `orcharness-kerneld --rpc-protocol`: the protocol it speaks on stdout, exit 0, and nothing
//! written anywhere (no data folder, lock or log), whatever the data folder it would use.

use std::process::Command;

const ORCHARNESS_KERNELD: &str = env!("CARGO_BIN_EXE_orcharness-kerneld");

#[test]
fn the_rpc_protocol_flag_prints_the_constant_and_touches_nothing() {
    // Alone, after the app's launch prefix (as Codescape starts it), and after the options
    // of a daemon on its standard streams.
    for args in [
        &["--rpc-protocol"][..],
        &["--orcharness-kerneld", "--rpc-protocol"],
        &["--stdio", "--data", "data", "--rpc-protocol"],
    ] {
        answers_and_touches_nothing(args);
    }
}

/// Through `local::run`, the entry the app's `run_if_asked` takes after its prefix.
#[test]
fn the_shared_entry_answers_the_flag_too() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let args = [
        "--orcharness-kerneld",
        "--data",
        data.to_str().unwrap(),
        "--rpc-protocol",
    ];
    orcharness_kernel_host::daemon::local::run(args.map(Into::into)).unwrap();
    assert!(!data.exists());
}

fn answers_and_touches_nothing(args: &[&str]) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let home = dir.path().join("home");
    std::fs::create_dir(&home).unwrap();
    let output = Command::new(ORCHARNESS_KERNELD)
        .args(args)
        .current_dir(dir.path())
        .env(orcharness_kernel_host::DATA_ENV, &data)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", home.join("share"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("LOCALAPPDATA", home.join("local"))
        .env("APPDATA", home.join("roaming"))
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("{}\n", orcharness_rpc::PROTOCOL_VERSION)
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    // Nothing was created: not the data folder it would open, nothing in HOME, nothing
    // beside them (a lock or a log next to the data folder).
    assert!(!data.exists());
    assert_eq!(std::fs::read_dir(&home).unwrap().count(), 0);
    let mut beside: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    beside.sort();
    assert_eq!(beside, ["home"]);
}

#[test]
fn the_release_version_requires_no_session_or_profile() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(ORCHARNESS_KERNELD)
        .arg("--version")
        .current_dir(dir.path())
        .env("ORCHARNESS_KERNEL_DATA", dir.path().join("profile"))
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        String::from_utf8(output.stdout).unwrap().trim(),
        concat!("orcharness-kerneld ", env!("CARGO_PKG_VERSION"))
    );
    assert!(dir.path().read_dir().unwrap().next().is_none());
}
