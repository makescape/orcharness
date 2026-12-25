//! Run the release installer and real CLI against a single local release directory.
#![cfg(all(unix, any(target_os = "macos", target_os = "linux")))]

use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = if cfg!(target_os = "macos") {
    "aarch64-apple-darwin"
} else {
    "x86_64-unknown-linux-gnu"
};

fn digest(path: &Path) -> String {
    Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn pack(root: &Path, archive: &Path, entries: &[&str]) {
    assert!(Command::new("tar")
        .arg("-czf")
        .arg(archive)
        .arg("-C")
        .arg(root)
        .args(entries)
        .env("COPYFILE_DISABLE", "1")
        .status()
        .unwrap()
        .success());
}

fn fixture(dir: &Path) -> Vec<serde_json::Value> {
    let program = format!("orcli-{VERSION}-{TARGET}");
    let cli = format!("orcli-{TARGET}.tar.gz");
    let host = format!("orcharness-kernel-{TARGET}.tar.gz");
    let sidecar = format!("orcharness-kernel-{TARGET}.json");
    let build = format!("{VERSION}+1234567");
    let rpc = orcharness_rpc::PROTOCOL_VERSION;
    fs::create_dir(dir.join(&program)).unwrap();
    fs::copy(
        env!("CARGO_BIN_EXE_orcli"),
        dir.join(&program).join("orcli"),
    )
    .unwrap();
    pack(dir, &dir.join(&cli), &[&program]);
    fs::create_dir(dir.join("bin")).unwrap();
    let daemon = dir.join("bin/orcharness-kerneld");
    fs::write(
        &daemon,
        format!("#!/bin/sh\n[ \"$1\" = --rpc-protocol ] || exit 3\necho {rpc}\n"),
    )
    .unwrap();
    fs::set_permissions(&daemon, fs::Permissions::from_mode(0o755)).unwrap();
    let manifest = json!({
        "format": 1, "id": "orcharness", "version": build, "target": TARGET, "rpcProtocol": rpc,
        "launch": {"protocol": 1, "program": "bin/orcharness-kerneld"},
        "files": {"bin/orcharness-kerneld": {"sha256": digest(&daemon), "executable": true}}
    });
    fs::write(dir.join("harness.json"), manifest.to_string()).unwrap();
    fs::write(dir.join(&sidecar), manifest.to_string()).unwrap();
    pack(
        dir,
        &dir.join(&host),
        &["harness.json", "bin/orcharness-kerneld"],
    );
    let checksums = [&cli, &sidecar, &host]
        .map(|name| format!("{}  {name}\n", digest(&dir.join(name))))
        .concat();
    fs::write(dir.join("SHA256SUMS"), checksums).unwrap();
    [&cli[..], &sidecar, &host, "SHA256SUMS"].map(|name| {
        json!({"name": name, "browser_download_url": format!("file://{}",dir.join(name).display())})
    }).into()
}

#[test]
fn installer_requires_the_exact_cli_and_host_tag_and_preserves_a_previous_home() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let home = dir.join("home with spaces");
    let assets = fixture(dir);
    let tag = format!("v{VERSION}");
    let build = format!("{VERSION}+1234567");
    let releases = dir.join("releases.json");
    let run = |args: &[&str]| {
        Command::new("bash")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-release.sh"))
            .arg("--no-link")
            .args(args)
            .env("HOME", dir)
            .env("ORCLI_HOME", &home)
            .env("ORCLI_LANG", "en")
            .env_remove("ORCLI_PROFILE")
            .env("ORCLI_RELEASE_URL", format!("file://{}", dir.display()))
            .env(
                "ORCLI_HARNESS_RELEASES",
                format!("file://{}", releases.display()),
            )
            .output()
            .unwrap()
    };
    let previous = home.join("harness/current");
    let installed = home.join("bin/orcli");
    let old = json!({"tag_name": "v0.6.8", "assets": assets});
    fs::write(&releases, json!([old]).to_string()).unwrap();
    let refusal = run(&[]);
    assert!(!refusal.status.success());
    assert!(
        String::from_utf8_lossy(&refusal.stderr).contains(&tag),
        "{refusal:?}"
    );
    assert!(!installed.exists() && !previous.exists());
    fs::write(
        &releases,
        json!([old, {"tag_name": tag, "assets": assets}]).to_string(),
    )
    .unwrap();
    let different = if VERSION == "0.1.9" {
        "v0.1.10"
    } else {
        "v0.1.9"
    };
    let mismatch = run(&["--version", different]);
    assert!(!mismatch.status.success());
    assert!(
        String::from_utf8_lossy(&mismatch.stderr).contains("expected"),
        "{mismatch:?}"
    );
    assert!(!installed.exists() && !previous.exists());
    let manual = home.join("harness/manual/harness.json");
    fs::create_dir_all(manual.parent().unwrap()).unwrap();
    fs::write(&manual, "manual").unwrap();
    fs::write(&previous, "0.6.8+9a6a084\n").unwrap();
    let refusal = run(&[]);
    assert!(!refusal.status.success());
    assert!(
        String::from_utf8_lossy(&refusal.stderr).contains("ORCLI_HOME"),
        "{refusal:?}"
    );
    assert!(!installed.exists());
    assert_eq!(fs::read_to_string(&previous).unwrap(), "0.6.8+9a6a084\n");
    fs::remove_file(&previous).unwrap();
    let journal = home.join("data/journal");
    fs::create_dir_all(journal.parent().unwrap()).unwrap();
    fs::write(&journal, "retained").unwrap();
    let refusal = run(&[]);
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("ORCLI_HOME"));
    assert_eq!(fs::read_to_string(&journal).unwrap(), "retained");
    assert!(!installed.exists() && !previous.exists());
    fs::remove_file(&journal).unwrap();
    let collision = home.join("harness").join(&build);
    fs::create_dir(&collision).unwrap();
    fs::write(collision.join("harness.json"), "manual").unwrap();
    let refusal = run(&[]);
    assert!(!refusal.status.success());
    assert!(String::from_utf8_lossy(&refusal.stderr).contains("ORCLI_HOME"));
    assert_eq!(
        fs::read_to_string(collision.join("harness.json")).unwrap(),
        "manual"
    );
    assert!(!installed.exists() && !previous.exists());
    fs::write(&previous, format!("{build}\n")).unwrap();
    let refusal = run(&[]);
    assert!(!refusal.status.success());
    assert_eq!(
        fs::read_to_string(collision.join("harness.json")).unwrap(),
        "manual"
    );
    fs::remove_file(&previous).unwrap();
    fs::remove_dir_all(collision).unwrap();
    fs::write(
        &releases,
        json!([old, {"tag_name": tag, "prerelease":true, "assets":assets}]).to_string(),
    )
    .unwrap();
    assert!(!run(&[]).status.success());
    let valid = run(&["--version", VERSION]);
    assert!(valid.status.success(), "{valid:?}");
    assert_eq!(fs::read_to_string(&previous).unwrap(), format!("{build}\n"));
    assert_eq!(
        digest(&installed),
        digest(Path::new(env!("CARGO_BIN_EXE_orcli")))
    );
    assert_eq!(fs::read_to_string(manual).unwrap(), "manual");
}

/// Intercept both curl entry points so the public installation path runs with
/// no ORCLI_* configuration and cannot contact GitHub or resolve a floating tag.
#[test]
fn public_preview_uses_only_the_requested_tag_and_leaves_public_updates_off() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let mut assets = fixture(dir);
    let tag = format!("v{VERSION}");
    let base = format!("https://github.com/makescape/orcharness/releases/download/{tag}");
    let endpoint = format!("https://api.github.com/repos/makescape/orcharness/releases/tags/{tag}");
    for asset in &mut assets {
        let name = asset["name"].as_str().unwrap();
        asset["browser_download_url"] = format!("{base}/{name}").into();
    }
    let release = dir.join("release.json");
    let log = dir.join("requests");
    let tools = dir.join("tools");
    fs::create_dir(&tools).unwrap();
    let curl = tools.join("curl");
    fs::write(
        &curl,
        r#"#!/bin/sh
set -eu
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o) shift; output=$1 ;;
        *) url=$1 ;;
    esac
    shift
done
printf '%s\n' "$url" >> "$HOME/requests"
case "$url" in
    "$TEST_ENDPOINT") input=release.json ;;
    "$TEST_BASE/"*) input=${url##*/} ;;
    *) exit 70 ;;
esac
cp "$HOME/$input" "$output"
"#,
    )
    .unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::join_paths(
        std::iter::once(tools).chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let command = |program: &Path| {
        let mut cmd = Command::new(program);
        cmd.env_clear()
            .current_dir(dir)
            .env("HOME", dir)
            .env("PATH", &path)
            .env("TEST_BASE", &base)
            .env("TEST_ENDPOINT", &endpoint);
        cmd
    };
    let install = |args: &[&str]| {
        command(Path::new("bash"))
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install-release.sh"))
            .arg("--no-link")
            .args(args)
            .output()
            .unwrap()
    };
    let home = dir.join(if cfg!(target_os = "macos") {
        "Library/Application Support/orcli"
    } else {
        ".local/share/orcli"
    });
    let cli = home.join("bin/orcli");
    let pointer = home.join("harness/current");
    let pinned = ["--version", tag.as_str()];
    let preview = json!({"tag_name": tag, "prerelease":true, "draft":false, "assets":assets});
    for (field, wrong) in [("tag_name", json!("v0.6.8")), ("draft", json!(true))] {
        let mut invalid = preview.clone();
        invalid[field] = wrong;
        fs::write(&release, invalid.to_string()).unwrap();
        assert!(!install(&pinned).status.success());
        assert!(!cli.exists() && !pointer.exists());
    }
    fs::write(&release, preview.to_string()).unwrap();
    // Keep the sidecar checksum valid. The incompatible protocol must still
    // stop this exact prerelease before its host archive is downloaded.
    let sidecar = dir.join(format!("orcharness-kernel-{TARGET}.json"));
    let saved = fs::read(&sidecar).unwrap();
    let sums = dir.join("SHA256SUMS");
    let checksums = fs::read_to_string(&sums).unwrap();
    let correct = digest(&sidecar);
    let mut incompatible: serde_json::Value = serde_json::from_slice(&saved).unwrap();
    incompatible["rpcProtocol"] = (orcharness_rpc::PROTOCOL_VERSION + 1).into();
    fs::write(&sidecar, incompatible.to_string()).unwrap();
    fs::write(&sums, checksums.replace(&correct, &digest(&sidecar))).unwrap();
    let refused = install(&pinned);
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("RPC"),
        "{refused:?}"
    );
    assert!(!cli.exists() && !pointer.exists());
    assert!(!fs::read_to_string(&log)
        .unwrap()
        .contains(&format!("orcharness-kernel-{TARGET}.tar.gz")));
    fs::write(&sidecar, saved).unwrap();
    fs::write(&sums, checksums).unwrap();
    fs::write(&log, "").unwrap();
    let result = install(&pinned);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        fs::read_to_string(&pointer).unwrap(),
        format!("{VERSION}+1234567\n")
    );
    let requests = fs::read_to_string(&log).unwrap();
    assert_eq!(requests.lines().filter(|url| *url == endpoint).count(), 1);
    assert!(requests
        .lines()
        .all(|url| url == endpoint || url.starts_with(&base)));
    assert!(command(&cli)
        .args(["update", "--check"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!command(&cli)
        .args(["harness", "update"])
        .output()
        .unwrap()
        .status
        .success());
    assert!(!install(&[]).status.success());
    for rejected in [
        "v0.1.4",
        "v0.1.05",
        "v0.1.1000",
        "v0.0.3",
        "v0.6.8",
        "v0.1.5-beta.1",
    ] {
        assert!(!install(&["--version", rejected]).status.success());
    }
    assert_eq!(fs::read_to_string(&log).unwrap(), requests);
}
