//! `scripts/install.sh` run without a terminal, with a fake `cargo` that puts this build of
//! orcli and a stand-in daemon where the script looks for them: a harness of another
//! RPC protocol is refused before anything installed changes. Also exercises uninstall.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn executable(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// A orcharness checkout as the script reads it: its version and its RPC protocol.
fn harness(dir: &Path, version: &str, protocol: u32) {
    let rpc = dir.join("rpc/src");
    std::fs::create_dir_all(&rpc).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        format!("[workspace.package]\nversion = \"{version}\"\n"),
    )
    .unwrap();
    std::fs::write(
        rpc.join("lib.rs"),
        format!("pub const PROTOCOL_VERSION: u32 = {protocol};\n"),
    )
    .unwrap();
}

fn install(root: &Path, home: &Path, harness: &Path, extra: &[&str]) -> Output {
    install_with(root, home, harness, extra, &[])
}

fn install_with(
    root: &Path,
    home: &Path,
    harness: &Path,
    extra: &[&str],
    env: &[(&str, &str)],
) -> Output {
    let path = format!(
        "{}:{}",
        root.join("fake-bin").display(),
        std::env::var("PATH").unwrap_or_default()
    );
    Command::new("bash")
        .arg(root.join("scripts/install.sh"))
        .arg("--harness")
        .arg(harness)
        .arg("--home")
        .arg(home)
        .arg("--no-link")
        .args(extra)
        .env("PATH", path)
        .env("HOME", root)
        .env("ORCLI_LANG", "fr")
        .env("FAKE_ORCLI", env!("CARGO_BIN_EXE_orcli"))
        .env("FAKE_VERSION", VERSION)
        .env_remove("CARGO_TARGET_DIR")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

#[test]
fn check_package_reaps_its_candidate_on_interrupt_without_touching_checks() {
    let dir = tempfile::tempdir().unwrap();
    let package = dir.path().join("package");
    let daemon = package.join("daemon");
    executable(
        &daemon,
        "#!/bin/sh\necho $$ > candidate.pid\nexec sleep 60\n",
    );
    let manifest = serde_json::json!({
        "version": "fixture",
        "rpcProtocol": orcharness_rpc::PROTOCOL_VERSION,
        "launch": { "program": "daemon" }
    });
    std::fs::write(package.join("harness.json"), manifest.to_string()).unwrap();

    let unrelated = dir.path().join("unrelated");
    std::fs::create_dir(&unrelated).unwrap();
    std::fs::write(unrelated.join("keep"), "keep").unwrap();
    let checks = dir.path().join("checks");
    std::os::unix::fs::symlink(&unrelated, &checks).unwrap();
    let mut cli = Command::new(env!("CARGO_BIN_EXE_orcli"))
        .arg("check-package")
        .arg(&package)
        .current_dir(dir.path())
        .env("ORCLI_HOME", dir.path())
        .env("ORCLI_LANG", "en")
        .env_remove("ORCLI_PROFILE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid_file = dir.path().join("candidate.pid");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let candidate = loop {
        let pid = read(&pid_file).trim().parse::<i32>();
        if let Ok(pid) = pid {
            break pid;
        }
        if std::time::Instant::now() >= deadline {
            let _ = cli.kill();
            let output = cli.wait_with_output().unwrap();
            panic!("candidate did not start: {output:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    // SAFETY: the PID is the installer fixture we spawned and have not yet waited for.
    assert_eq!(unsafe { libc::kill(cli.id() as i32, libc::SIGINT) }, 0);
    let output = cli.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(130), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("package check interrupted"));
    // SAFETY: signal zero checks existence and sends no signal to the candidate.
    assert_eq!(unsafe { libc::kill(candidate, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    assert_eq!(std::fs::read_link(checks).unwrap(), unrelated);
    assert_eq!(read(&unrelated.join("keep")), "keep");
    assert_eq!(entries(&unrelated), ["keep"]);
}

/// What the harness folder holds, the staging folder included if one was left.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn uninstall_keeps_data_by_default_and_only_removes_its_own_link() {
    let dir = tempfile::tempdir().unwrap();
    let install = dir.path().join("orcli");
    let bin = install.join("bin/orcli");
    executable(&bin, "#!/bin/sh\nexit 0\n");
    std::fs::create_dir(install.join("harness")).unwrap();
    std::fs::create_dir(install.join("data")).unwrap();
    std::fs::write(install.join("data/journal"), "fixture journal").unwrap();
    std::fs::write(install.join("history.jsonl"), "fixture history").unwrap();
    std::fs::write(install.join("last.json"), "fixture choices").unwrap();
    let link = dir.path().join(".local/bin/orcli");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&bin, &link).unwrap();
    let uninstall = |args: &[&str]| {
        Command::new("bash")
            .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/uninstall.sh"))
            .args(args)
            .env("HOME", dir.path())
            .env("ORCLI_HOME", &install)
            .env("ORCLI_LANG", "en")
            .output()
            .unwrap()
    };
    let missing = uninstall(&["--home"]);
    assert!(!missing.status.success(), "{missing:?}");
    assert!(String::from_utf8_lossy(&missing.stderr).contains("--home expects a folder"));
    let retained = uninstall(&[]);
    assert!(retained.status.success(), "{retained:?}");
    assert!(!link.is_symlink());
    assert!(!install.join("bin").exists() && !install.join("harness").exists());
    assert_eq!(read(&install.join("data/journal")), "fixture journal");
    assert_eq!(read(&install.join("history.jsonl")), "fixture history");
    assert_eq!(read(&install.join("last.json")), "fixture choices");

    let other = dir.path().join("other-orcli");
    executable(&other, "#!/bin/sh\nexit 0\n");
    std::os::unix::fs::symlink(&other, &link).unwrap();
    let purged = uninstall(&["--purge"]);
    assert!(purged.status.success(), "{purged:?}");
    assert!(!install.exists());
    assert_eq!(std::fs::read_link(link).unwrap(), other);
    assert!(other.is_file());
}

#[cfg(target_os = "linux")]
#[test]
fn a_relative_xdg_data_home_never_targets_the_current_working_directory() {
    let dir = tempfile::tempdir().unwrap();
    let local = dir.path().join("relative/orcli/bin/orcli");
    let installed = dir.path().join(".local/share/orcli/bin/orcli");
    executable(&local, "#!/bin/sh\nexit 0\n");
    executable(&installed, "#!/bin/sh\nexit 0\n");
    let output = Command::new("bash")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/uninstall.sh"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("XDG_DATA_HOME", "relative")
        .env_remove("ORCLI_HOME")
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(local.exists());
    assert!(!installed.exists());
}

const VERSION: &str = env!("CARGO_PKG_VERSION");
const LOCAL: &str = concat!(env!("CARGO_PKG_VERSION"), "+inconnu-local");
const SECOND: &str = concat!(env!("CARGO_PKG_VERSION"), "+a1b2c3d-local");
const OLD_CLI: &str = concat!("#!/bin/sh\necho 'orcli ", env!("CARGO_PKG_VERSION"), "'\n");

/// A workspace with its script, an empty home, a second checkout and a local cargo shim.
fn fixture(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let root = dir.join("workspace/clients/orcli");
    let home = dir.join("home");
    let checkout = dir.join("orcharness");
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/install.sh"),
        root.join("scripts/install.sh"),
    )
    .unwrap();
    // `cargo build` puts this orcli, or a daemon whose `--rpc-protocol` prints the
    // protocol of the checkout's lib.rs (FAKE_DAEMON_PROTOCOL instead; `1`: a daemon older
    // than the flag, which refuses it; `mute`: one that never answers).
    executable(
        &root.join("fake-bin/cargo"),
        r#"#!/bin/sh
case " $* " in *" --release "*) flavor=release ;; *) flavor=debug ;; esac
out="${CARGO_TARGET_DIR:-$PWD/target}/$flavor"
mkdir -p "$out"
case " $* " in
  *" orcharness-bash "*)
    program=orcharness-bash
    cat > "$out/$program" <<'EOF'
#!/bin/sh
[ "$1" = --harness-id ] && { echo orcharness-bash; exit 0; }
[ "$1" = --version ] && { echo "orcharness-bash $FAKE_VERSION"; exit 0; }
[ "$1" = --rpc-protocol ] && { echo "${FAKE_DAEMON_PROTOCOL:-4}"; exit 0; }
exit 3
EOF
    chmod 755 "$out/$program" ;;
  *" orcharness-kerneld "*)
    program=orcharness-kerneld
    protocol=$(sed -n 's/.*PROTOCOL_VERSION: u32 = \([0-9]*\);.*/\1/p' rpc/src/lib.rs)
    protocol=${FAKE_DAEMON_PROTOCOL:-$protocol}
    if [ "$protocol" = mute ]; then
      body='exec sleep 60'
    elif [ "$protocol" = 1 ]; then
      body='echo "orcharness-kerneld : option inconnue : $1" >&2
exit 1'
    else
      body="[ \"\$1\" = --rpc-protocol ] && { echo $protocol; exit 0; }
exit 3"
    fi
    printf '#!/bin/sh\n%s\n' "$body" > "$out/$program"
    chmod 755 "$out/$program" ;;
  *) program=orcli; cp "$FAKE_ORCLI" "$out/$program" ;;
esac
case " $* " in *" --message-format=json-render-diagnostics "*) ;; *) exit 0 ;; esac
echo '{"reason":"compiler-artifact","executable":null}'
path=$(printf '%s' "$out/$program" | sed 's/["\\]/\\&/g')
report=$(printf '{"reason":"compiler-artifact","target":{"name":"%s"},"executable":"%s","fresh":true}' "$program" "$path")
[ "$FAKE_REPORT" = missing ] || printf '%s\n' "$report"
[ "$FAKE_REPORT" != duplicate ] || printf '%s\n' "$report"
[ "$FAKE_REPORT" != failed ] || exit 1
echo '{"reason":"build-finished","success":true}'
"#,
    );
    (root, home, checkout)
}

#[test]
fn local_install_uses_the_cargo_artifact_and_rejects_missing_or_ambiguous_reports() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    harness(&checkout, VERSION, orcharness_rpc::PROTOCOL_VERSION);
    let target = dir.path().join("custom \"target\" \\ artifacts");
    let env = [("CARGO_TARGET_DIR", target.to_str().unwrap())];
    let stale = "#!/bin/sh\nexit 29\n";
    executable(&dir.path().join("workspace/target/debug/orcli"), stale);
    executable(&checkout.join("target/debug/orcharness-kerneld"), stale);
    executable(&checkout.join("target/debug/orcharness-bash"), stale);
    for args in [
        &["--debug"][..],
        &["--debug", "--skip-harness"],
        &["--debug", "--bash"],
    ] {
        let result = install_with(&root, &home, &checkout, args, &env);
        assert!(result.status.success(), "{result:?}");
    }
    let cli = home.join("bin/orcli");
    std::fs::write(&cli, OLD_CLI).unwrap();
    for state in ["missing", "duplicate", "failed"] {
        let failed = install_with(&root, &home, &checkout, &[], &[("FAKE_REPORT", state)]);
        assert!(!failed.status.success(), "{state}: {failed:?}");
        assert_eq!(read(&cli), OLD_CLI);
        assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
    }
}

#[test]
fn local_install_verifies_the_optional_bridge_before_changing_the_pair() {
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    harness(&checkout, VERSION, orcharness_rpc::PROTOCOL_VERSION);
    executable(
        &root.join("fake-bin/rustc"),
        "#!/bin/sh\necho 'host: test-host'\n",
    );
    assert!(install(&root, &home, &checkout, &[]).status.success());
    let cli = home.join("bin/orcli");
    std::fs::write(&cli, OLD_CLI).unwrap();
    executable(
        &root.join("fake-bin/git"),
        "#!/bin/sh\ncase \"$*\" in *rev-parse*) echo a1b2c3d0123456789abcdef0123456789abcdef0;; esac\n",
    );

    let sdk = checkout.join("kernel/claude-sdk/dist");
    let name = "orcharness-kernel-claude-sdk";
    let digest: String = Sha256::digest(b"fixture")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    executable(&sdk.join(name), "fixture");
    executable(&sdk.join("other"), "fixture");
    let metadata = serde_json::json!({"executable":name, "sha256":digest});
    std::fs::write(sdk.join("bridge.json"), metadata.to_string()).unwrap();
    let manifest = serde_json::json!({
        "target":"test-host", "harnessVersion":VERSION, "executable":name, "sha256":digest
    });
    for (field, value) in [
        ("harnessVersion", "0.6.8"),
        ("target", "other-host"),
        ("executable", "other"),
        ("sha256", "bad"),
    ] {
        let mut bad = manifest.clone();
        bad[field] = value.into();
        std::fs::write(sdk.join("manifest.json"), bad.to_string()).unwrap();
        let result = install(&root, &home, &checkout, &[]);
        assert!(!result.status.success(), "{field}: {result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("claude-sdk"));
        assert_eq!(read(&cli), OLD_CLI);
        assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
        assert_eq!(
            entries(&home.join("harness")),
            [LOCAL, "current", "install.lock"]
        );
    }
    assert!(install(&root, &home, &checkout, &["--skip-harness"])
        .status
        .success());
    std::fs::write(sdk.join("manifest.json"), manifest.to_string()).unwrap();
    let result = install(&root, &home, &checkout, &[]);
    assert!(result.status.success(), "{result:?}");
    assert_eq!(
        read(&home.join(format!("harness/{SECOND}/bin/{name}"))),
        "fixture"
    );
}

#[test]
fn local_install_does_not_replace_a_standalone_profile_or_an_unrelated_package() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    harness(&checkout, VERSION, 4);
    let packages = home.join("harness");
    let other = packages.join("manual/harness.json");
    std::fs::create_dir_all(other.parent().unwrap()).unwrap();
    std::fs::write(&other, "manual package").unwrap();
    let old = home.join("bin/orcli");
    executable(&old, "#!/bin/sh\necho 'orcli 0.2.9'\n");
    for args in [&[][..], &["--bash"], &["--skip-harness"]] {
        let refusal = install(&root, &home, &checkout, args);
        assert!(!refusal.status.success());
        assert!(String::from_utf8_lossy(&refusal.stderr).contains("ORCLI_HOME"));
        assert!(read(&old).contains("0.2.9"));
    }
    executable(&old, OLD_CLI);
    std::fs::write(packages.join("current"), "0.6.8+9a6a084\n").unwrap();
    assert!(!install(&root, &home, &checkout, &[]).status.success());
    assert_eq!(read(&old), OLD_CLI);
    assert_eq!(read(&packages.join("current")), "0.6.8+9a6a084\n");
    std::fs::remove_file(packages.join("current")).unwrap();
    assert!(install(&root, &home, &checkout, &[]).status.success());
    assert_eq!(read(&other), "manual package");
}

#[test]
fn local_install_requires_a_matching_checkout_and_never_claims_retained_data() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    for version in [
        "0.6.8",
        if VERSION == "0.0.9" {
            "0.0.10"
        } else {
            "0.0.9"
        },
    ] {
        harness(&checkout, version, 4);
        for args in [&[][..], &["--bash"]] {
            let failed = install(&root, &home, &checkout, args);
            assert!(!failed.status.success(), "{failed:?}");
            assert!(String::from_utf8_lossy(&failed.stderr).contains("correspondre"));
            assert!(!home.exists());
        }
    }

    harness(&checkout, VERSION, 4);
    for artifact in [
        "data/journal",
        "bash-data/session",
        "history.jsonl",
        "last.json",
    ] {
        let kept = home.join(artifact);
        std::fs::create_dir_all(kept.parent().unwrap()).unwrap();
        std::fs::write(&kept, "untouched").unwrap();
        for args in [&[][..], &["--bash"], &["--skip-harness"]] {
            let failed = install(&root, &home, &checkout, args);
            assert!(!failed.status.success(), "{failed:?}");
            assert!(String::from_utf8_lossy(&failed.stderr).contains("ORCLI_HOME"));
            assert_eq!(read(&kept), "untouched");
            assert!(!home.join("bin/orcli").exists());
            assert!(!home.join("harness/current").exists());
        }
        std::fs::remove_file(kept).unwrap();
    }
    assert!(install(&root, &home, &checkout, &[]).status.success());
    let kept = home.join("data/journal");
    std::fs::write(&kept, "current data").unwrap();
    assert!(install(&root, &home, &checkout, &[]).status.success());
    assert_eq!(read(&kept), "current data");
    assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
}

#[test]
fn installers_leave_an_unrelated_command_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let command = dir.path().join(".local/bin/orcli");
    executable(&command, "#!/bin/sh\necho 'another installation'\n");
    let home = dir.path().join("another-home");
    for name in ["install.sh", "install-release.sh"] {
        let refusal = Command::new("bash")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("scripts")
                    .join(name),
            )
            .env("HOME", dir.path())
            .env("ORCLI_HOME", &home)
            .env("ORCLI_RELEASE_URL", "file:///missing-fixture")
            .output()
            .unwrap();
        assert!(!refusal.status.success());
        assert!(String::from_utf8_lossy(&refusal.stderr).contains("--no-link"));
        assert!(read(&command).contains("another installation"));
        assert!(!home.exists());
    }
}

#[test]
fn the_bash_option_installs_both_binaries_in_a_clean_home() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    let home = home.with_file_name("home with spaces");
    harness(&checkout, VERSION, 4);
    let result = install(&root, &home, &checkout, &["--bash"]);
    assert!(result.status.success(), "{result:?}");
    let stdout = String::from_utf8_lossy(&result.stdout);
    let bash = home.join("bin/orcharness-bash");
    let quoted = bash.to_string_lossy().replace(' ', "\\ ");
    assert!(
        stdout
            .lines()
            .last()
            .unwrap()
            .ends_with(&format!(" --harness {quoted} doctor")),
        "{stdout}"
    );
    assert!(home.join("bin/orcli").is_file());
    assert!(home.join("bin/orcharness-bash").is_file());
    assert!(!home.join("harness/current").exists());
    let login = Command::new(home.join("bin/orcli"))
        .args(["--harness", "bash", "login", "grok"])
        .env("ORCLI_HOME", &home)
        .env("ORCLI_LANG", "en")
        .env_remove("ORCLI_BASH_HARNESS")
        .output()
        .unwrap();
    // The test binary rejects login. orcli reached it through its own installation.
    assert!(!login.status.success());
    assert!(String::from_utf8_lossy(&login.stderr).contains("Sign-in did not finish"));

    std::fs::write(home.join("bin/orcli"), OLD_CLI).unwrap();
    let refused = install_with(
        &root,
        &home,
        &checkout,
        &["--bash"],
        &[("FAKE_DAEMON_PROTOCOL", "2")],
    );
    assert!(!refused.status.success());
    assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);
    let refused = install_with(
        &root,
        &home,
        &checkout,
        &["--bash"],
        &[("FAKE_VERSION", "0.6.8")],
    );
    assert!(!refused.status.success());
    assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);
}

#[test]
fn a_harness_of_another_protocol_is_refused_before_the_installed_pair_changes() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());

    // A pair of the same protocol: installed.
    harness(&checkout, VERSION, 4);
    let first = install(&root, &home, &checkout, &[]);
    assert!(first.status.success(), "{first:?}");
    assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
    let manifest = read(&home.join(format!("harness/{LOCAL}/harness.json")));
    assert!(manifest.contains("\"rpcProtocol\": 4"), "{manifest}");
    assert!(home
        .join(format!("harness/{LOCAL}/bin/orcharness-kerneld"))
        .is_file());
    // Stands for the orcli installed before: a refusal must leave it.
    std::fs::write(home.join("bin/orcli"), OLD_CLI).unwrap();

    // A harness of protocol 2: refused, nothing installed changes, nothing left behind.
    harness(&checkout, VERSION, 2);
    let refused = install(&root, &home, &checkout, &[]);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(!refused.status.success());
    assert!(
        stderr.contains("parle le protocole RPC 2, ce orcli")
            && stderr.contains("l'installation précédente reste en place"),
        "{stderr}"
    );
    assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
    assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);
    assert_eq!(
        entries(&home.join("harness")),
        [LOCAL, "current", "install.lock"]
    );

    // A fresh manifest beside a stale daemon (protocol 1), then a daemon that never answers:
    // check-package starts the daemon, so both are refused, the installed pair kept.
    harness(&checkout, VERSION, 4);
    for (daemon, said) in [
        ("1", "il ne répond pas à --rpc-protocol"),
        ("mute", "il n’a pas répondu à --rpc-protocol"),
    ] {
        let refused = install_with(
            &root,
            &home,
            &checkout,
            &[],
            &[("FAKE_DAEMON_PROTOCOL", daemon)],
        );
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(!refused.status.success(), "{daemon}: {stderr}");
        assert!(stderr.contains(said), "{daemon}: {stderr}");
        assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
        assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);
        assert_eq!(
            entries(&home.join("harness")),
            [LOCAL, "current", "install.lock"]
        );
    }

    // orcli alone, while the installed harness speaks protocol 2: refused as well.
    let active = home.join(format!("harness/{LOCAL}/harness.json"));
    std::fs::write(
        &active,
        manifest.replace("\"rpcProtocol\": 4", "\"rpcProtocol\": 2"),
    )
    .unwrap();
    let alone = install(&root, &home, &checkout, &["--skip-harness"]);
    let stderr = String::from_utf8_lossy(&alone.stderr);
    assert!(!alone.status.success());
    assert!(
        stderr.contains("harness installé refusé par ce orcli"),
        "{stderr}"
    );
    assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);

    // The same, with the installed harness of its protocol: orcli is replaced.
    std::fs::write(&active, &manifest).unwrap();
    let accepted = install(&root, &home, &checkout, &["--skip-harness"]);
    assert!(accepted.status.success(), "{accepted:?}");
    assert_ne!(read(&home.join("bin/orcli")), OLD_CLI);
    // The checks wrote nothing: the install's home holds its two folders, nothing else.
    assert_eq!(entries(&home), ["bin", "harness"]);
}

/// The new orcli cannot be written (its folder refuses it) after the new harness was
/// accepted: the pair installed before stays whole, its harness still the active one.
#[test]
fn a_orcli_that_cannot_be_copied_leaves_the_installed_pair() {
    let dir = tempfile::tempdir().unwrap();
    let (root, home, checkout) = fixture(dir.path());
    harness(&checkout, VERSION, 4);
    let first = install(&root, &home, &checkout, &[]);
    assert!(first.status.success(), "{first:?}");
    std::fs::write(home.join("bin/orcli"), OLD_CLI).unwrap();

    let bin = home.join("bin");
    let mode = |mode| std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(mode));
    executable(
        &root.join("fake-bin/git"),
        "#!/bin/sh\ncase \"$*\" in *rev-parse*) echo a1b2c3d0123456789abcdef0123456789abcdef0;; esac\n",
    );
    mode(0o555).unwrap();
    let failed = install(&root, &home, &checkout, &[]);
    mode(0o755).unwrap();
    assert!(!failed.status.success(), "{failed:?}");
    assert_eq!(read(&home.join("harness/current")), format!("{LOCAL}\n"));
    assert_eq!(read(&home.join("bin/orcli")), OLD_CLI);
    assert_eq!(
        entries(&home.join("harness")),
        [LOCAL, "current", "install.lock"]
    );
    assert_eq!(entries(&bin), ["orcli"]);

    // Once it can be written, the same install switches the pair and keeps previous packages.
    let second = install(&root, &home, &checkout, &[]);
    assert!(second.status.success(), "{second:?}");
    assert_eq!(read(&home.join("harness/current")), format!("{SECOND}\n"));
    assert_ne!(read(&home.join("bin/orcli")), OLD_CLI);
    assert_eq!(
        entries(&home.join("harness")),
        [SECOND, LOCAL, "current", "install.lock"]
    );
    assert_eq!(entries(&bin), ["orcli"]);
}

/// The scripts speak English unless `ORCLI_LANG` is `fr`, as orcli does: an error
/// and the help of each, in both languages.
#[test]
fn the_scripts_speak_english_by_default_and_french_when_asked() {
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts");
    let run = |script: &str, arg: &str, lang: Option<&str>| {
        let mut command = Command::new("bash");
        command
            .arg(scripts.join(script))
            .arg(arg)
            .env_remove("ORCLI_LANG");
        if let Some(lang) = lang {
            command.env("ORCLI_LANG", lang);
        }
        let output = command.stdin(Stdio::null()).output().unwrap();
        let said = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(said).unwrap())
    };
    for script in ["install.sh", "install-release.sh", "uninstall.sh"] {
        let (ok, english) = run(script, "--nope", None);
        assert!(
            !ok && english.starts_with("error: unknown option: --nope (see --help)"),
            "{english}"
        );
        let (ok, french) = run(script, "--nope", Some("fr"));
        assert!(
            !ok && french.starts_with("erreur : option inconnue : --nope (voir --help)"),
            "{french}"
        );
        let (ok, english) = run(script, "--help", Some("en"));
        assert!(
            ok && english.contains("--home <dir>") && !english.contains("dossier"),
            "{english}"
        );
        let (ok, french) = run(script, "--help", Some("fr"));
        assert!(ok && french.contains("--home <dossier>"), "{french}");
    }
}
