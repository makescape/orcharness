//! Native Windows installation fixture. The test executable doubles as the fake daemon.
#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|arg| arg == "--rpc-protocol") {
        assert_eq!(args[1], "--data");
        assert_eq!(args[2], r"\\.\NUL\orcli-check");
        let protocol = std::env::var("ORCLI_FIXTURE_DAEMON_PROTOCOL")
            .unwrap_or_else(|_| orcharness_rpc::PROTOCOL_VERSION.to_string());
        println!("{protocol}");
        return;
    }
    let name = "windows_installer_preserves_the_pair_and_adds_path_once";
    if args.iter().any(|arg| arg == "--list") {
        println!("{name}: test");
    } else if args.iter().all(|arg| {
        arg.to_str()
            .is_none_or(|arg| arg.starts_with('-') || name.contains(arg))
    }) {
        windows::install_and_verify();
        println!("test {name} ... ok");
    }
}

#[cfg(windows)]
mod windows {
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;
    use std::process::{Command, Output};

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    fn version(checkout: &Path, version: &str) {
        write(
            &checkout.join("Cargo.toml"),
            &format!("[workspace.package]\nversion = \"{version}\"\n"),
        );
        write(
            &checkout.join("rpc/src/lib.rs"),
            &format!(
                "pub const PROTOCOL_VERSION: u32 = {};\n",
                orcharness_rpc::PROTOCOL_VERSION
            ),
        );
    }

    fn verify_path_update(root: &Path, installer: &Path) {
        let path_test = root.join("path-test.ps1");
        write(
            &path_test,
            r#"
param([string]$Installer)
$tokens = $null
$errors = $null
$ast = [System.Management.Automation.Language.Parser]::ParseFile($Installer, [ref]$tokens, [ref]$errors)
if ($errors) { throw ($errors | Out-String) }
$helper = $ast.Find({
    param($node)
    $node -is [System.Management.Automation.Language.FunctionDefinitionAst] -and $node.Name -eq 'Add-PathEntry'
}, $true)
. ([ScriptBlock]::Create($helper.Extent.Text))
$bin = 'C:\Fixture Home\bin'
$once = Add-PathEntry 'C:\Existing' $bin
$twice = Add-PathEntry $once $bin
if ($once -ne "C:\Existing;$bin" -or $twice -ne $once) { throw "PATH differs: $twice" }
if ((Add-PathEntry '' $bin) -ne $bin) { throw 'Empty PATH was not initialized' }
"#,
        );
        let output = Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(path_test)
            .arg(installer)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    pub(super) fn install_and_verify() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("workspace/clients/orcli checkout");
        let checkout = dir.path().join("orcharness checkout");
        let home = dir.path().join("install home");
        let shims = dir.path().join("shims");
        fs::create_dir_all(root.join("scripts")).unwrap();
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts");
        for script in ["install.ps1", "install.cmd"] {
            fs::copy(source.join(script), root.join("scripts").join(script)).unwrap();
        }
        let out = dir.path().join("custom target/debug");
        for name in ["orcli", "orcharness-kerneld"] {
            let artifact = serde_json::json!({
                "reason": "compiler-artifact",
                "target": {"name": name},
                "executable": out.join(format!("{name}.exe"))
            });
            write(&out.join(format!("{name}.json")), &format!("{artifact}\n"));
        }
        write(
            &shims.join("cargo.cmd"),
            r#"@echo off
if /I "%CD%"=="%ORCLI_FIXTURE_HARNESS%" (
    copy /Y "%ORCLI_FIXTURE_DAEMON%" "%CARGO_TARGET_DIR%\debug\orcharness-kerneld.exe" > NUL || exit /b 1
    type "%CARGO_TARGET_DIR%\debug\orcharness-kerneld.json"
) else (
    copy /Y "%ORCLI_FIXTURE_CLI%" "%CARGO_TARGET_DIR%\debug\orcli.exe" > NUL || exit /b 1
    type "%CARGO_TARGET_DIR%\debug\orcli.json"
)
exit /b %ERRORLEVEL%
"#,
        );
        write(
            &shims.join("rustc.cmd"),
            "@echo host: x86_64-pc-windows-msvc\n",
        );
        write(&shims.join("git.cmd"), "@echo a1b2c3d\n");
        version(&checkout, env!("CARGO_PKG_VERSION"));
        let path = std::env::join_paths(std::iter::once(shims).chain(std::env::split_paths(
            &std::env::var_os("PATH").unwrap_or_default(),
        )))
        .unwrap();
        let cmd = root.join("scripts/install.cmd");
        let run_with = |lang, protocol: u32, skip: bool| -> Output {
            Command::new(&cmd)
                .args(["-Harness"])
                .arg(&checkout)
                .args(["-OrcliHome"])
                .arg(&home)
                .args(["-NoPath", "-DebugBuild"])
                .args(skip.then_some("-SkipHarness"))
                .env("PATH", &path)
                .env("CARGO_TARGET_DIR", out.parent().unwrap())
                .env("ORCLI_LANG", lang)
                .env("ORCLI_FIXTURE_HARNESS", &checkout)
                .env("ORCLI_FIXTURE_DAEMON", std::env::current_exe().unwrap())
                .env("ORCLI_FIXTURE_CLI", env!("CARGO_BIN_EXE_orcli"))
                .env("ORCLI_FIXTURE_DAEMON_PROTOCOL", protocol.to_string())
                .output()
                .unwrap()
        };
        let run = |lang, protocol| run_with(lang, protocol, false);
        let protocol = orcharness_rpc::PROTOCOL_VERSION;
        let first = run("en", protocol);
        assert!(first.status.success(), "{first:?}");
        let installed = home.join("bin/orcli.exe");
        let current = home.join("harness/current");
        let original = fs::read(&installed).unwrap();
        let original_pointer = fs::read(&current).unwrap();
        let active = String::from_utf8_lossy(&original_pointer);
        let daemon = home
            .join("harness")
            .join(active.trim())
            .join("bin/orcharness-kerneld.exe");
        let original_daemon = fs::read(&daemon).unwrap();

        let report = out.join("orcli.json");
        let artifact = fs::read_to_string(&report).unwrap();
        for invalid in [String::new(), artifact.repeat(2)] {
            write(&report, &invalid);
            let result = run("en", protocol);
            assert!(!result.status.success(), "{result:?}");
            assert!(String::from_utf8_lossy(&result.stderr).contains("Cargo did not report"));
            assert_eq!(fs::read(&installed).unwrap(), original);
            assert_eq!(fs::read(&current).unwrap(), original_pointer);
        }
        write(&report, &artifact);
        version(&checkout, "0.6.8");
        assert!(!run("en", protocol).status.success());
        assert_eq!(fs::read(&current).unwrap(), original_pointer);
        version(&checkout, env!("CARGO_PKG_VERSION"));
        write(&dir.path().join("shims/git.cmd"), "@echo b1c2d3e\n");
        let sdk = checkout.join("kernel/claude-sdk/dist");
        let name = "orcharness-kernel-claude-sdk.exe";
        let digest: String = Sha256::digest(b"fixture")
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        write(&sdk.join(name), "fixture");
        write(&sdk.join("other.exe"), "fixture");
        let metadata = serde_json::json!({"executable":name, "sha256":digest});
        write(&sdk.join("bridge.json"), &metadata.to_string());
        let manifest = serde_json::json!({
            "target":"x86_64-pc-windows-msvc", "harnessVersion":env!("CARGO_PKG_VERSION"),
            "executable":name, "sha256":digest
        });
        for (field, value) in [
            ("harnessVersion", "0.6.8"),
            ("target", "aarch64-apple-darwin"),
            ("executable", "other.exe"),
            ("sha256", "bad"),
        ] {
            let mut bad = manifest.clone();
            bad[field] = value.into();
            write(&sdk.join("manifest.json"), &bad.to_string());
            let result = run("en", protocol);
            assert!(!result.status.success(), "{field}: {result:?}");
            assert!(String::from_utf8_lossy(&result.stderr).contains("claude-sdk"));
            assert_eq!(fs::read(&installed).unwrap(), original);
            assert_eq!(fs::read(&current).unwrap(), original_pointer);
        }
        let alone = run_with("en", protocol, true);
        assert!(alone.status.success(), "{alone:?}");
        assert_eq!(fs::read(&current).unwrap(), original_pointer);
        write(&sdk.join("manifest.json"), &manifest.to_string());
        let refused = run("fr", protocol + 1);
        assert!(!refused.status.success(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("refusé par ce orcli"));
        assert_eq!(fs::read(&installed).unwrap(), original);
        assert_eq!(fs::read(&current).unwrap(), original_pointer);
        assert_eq!(fs::read(&daemon).unwrap(), original_daemon);

        let locked = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&installed)
            .unwrap();
        let refused = run("en", protocol);
        assert!(!refused.status.success(), "{refused:?}");
        assert!(String::from_utf8_lossy(&refused.stderr).contains("Could not replace"));
        drop(locked);
        assert_eq!(fs::read(&installed).unwrap(), original);
        assert_eq!(fs::read(&current).unwrap(), original_pointer);

        let retried = run("en", protocol);
        assert!(retried.status.success(), "{retried:?}");
        let active = fs::read_to_string(current).unwrap();
        assert_ne!(active.as_bytes(), original_pointer);
        assert_eq!(
            fs::read(
                home.join("harness")
                    .join(active.trim())
                    .join("bin")
                    .join(name)
            )
            .unwrap(),
            b"fixture"
        );
        // The published launcher has the same name but a different sibling script.
        let release = dir.path().join("release");
        fs::create_dir(&release).unwrap();
        let published = release.join("install.cmd");
        fs::copy(source.join("install.cmd"), &published).unwrap();
        fs::copy(
            source.join("install-release.ps1"),
            release.join("install.ps1"),
        )
        .unwrap();
        let unused = dir.path().join("help must not install");
        for (locale, expected) in [
            ("en", "Install orcli and its harness"),
            ("fr", "Installe orcli et son harness"),
        ] {
            for launcher in [&cmd, &published] {
                let help = Command::new(launcher)
                    .arg("--help")
                    .env("ORCLI_LANG", locale)
                    .env("ORCLI_HOME", &unused)
                    .env("ORCLI_RELEASE_URL", "file:///missing-release-fixture")
                    .output()
                    .unwrap();
                assert!(help.status.success(), "{help:?}");
                assert!(String::from_utf8_lossy(&help.stdout).contains(expected));
                assert!(!unused.exists());
            }
        }
        verify_path_update(dir.path(), &root.join("scripts/install.ps1"));
    }
}
