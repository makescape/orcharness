//! A bounded, shared runner for all contract suites declared by a driver.
use crate::engines::EngineChoice;
use std::path::Path;

#[cfg(unix)]
/// Runs the selected engine's offline contract against a candidate executable.
pub fn run(engine: EngineChoice, program: &Path, data: &Path) -> Result<(), String> {
    run_with_cargo(engine, program, data, Path::new("cargo"))
}

#[cfg(unix)]
fn run_with_cargo(
    engine: EngineChoice,
    program: &Path,
    data: &Path,
    cargo: &Path,
) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let contract = engine
        .contract()
        .ok_or_else(|| format!("{} declares no local validation contract", engine.name()))?;
    let program_env = engine.program_env().ok_or("engine program not declared")?;
    let program = std::fs::canonicalize(program).map_err(|e| e.to_string())?;
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let before = std::fs::metadata(&program).map_err(|e| e.to_string())?;
    let read_version =
        || crate::programs::version::read_engine(engine.id(), &program, scratch.path(), true);
    let found = read_version()?.ok_or("engine version unreadable")?;
    let result = super::result_for(engine.id(), found.clone())?;
    // One Cargo invocation keeps all targets under the same deadline. A failing
    // target, including a required check that would skip, fails the whole run.
    let mut child = Command::new(cargo)
        .args(["test", "--locked", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
        .args(["-p", contract.package])
        .args(contract.suites().flat_map(|suite| ["--test", suite]))
        .args(
            (!contract.features.is_empty())
                .then(|| ["--features".to_owned(), contract.features.join(",")])
                .into_iter()
                .flatten(),
        )
        .env(program_env, &program)
        .env(contract.version_env, &found)
        .env("ORCHARNESS_KERNEL_CONTRACT_REQUIRED", "1")
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = Instant::now() + Duration::from_secs(300);
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        if Instant::now() >= deadline {
            // The tests may have spawned CLI helpers: cancel the whole group.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.wait();
            return Err("contract interrupted after 5 minutes; no validation saved".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        return Err("engine contract failed; no validation saved".into());
    }
    let after = std::fs::metadata(&program).map_err(|e| e.to_string())?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || read_version()?.as_deref() != Some(&found)
    {
        return Err("the program changed during the tests; run the validation again".into());
    }
    super::save(data, result)?;
    println!(
        "{} {found} validated for {}; result saved in {}",
        engine.name(),
        super::platform(),
        data.join(super::FILE).display()
    );
    Ok(())
}

/// Refused here: the suites run on Unix only.
#[cfg(not(unix))]
pub fn run(_engine: EngineChoice, _program: &Path, _data: &Path) -> Result<(), String> {
    Err("the engine contract suites still have to be ported to this platform".into())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn claude_saves_one_result_only_after_both_required_suites_pass() {
        use crate::programs::version::tests::fake;
        let data = tempfile::tempdir().unwrap();
        let engine = EngineChoice::parse("claude").unwrap();
        let program = fake(data.path(), "candidate", "echo '9.9.9 (Claude Code)'");
        let cargo = fake(
            data.path(),
            "cargo",
            r#"set -eu
test "$ORCHARNESS_KERNEL_CONTRACT_REQUIRED" = 1
test "$ORCHARNESS_KERNEL_CLAUDE_CONTRACT_VERSION" = 9.9.9
test -x "$ORCHARNESS_KERNEL_CLAUDE"
test "$1 $2 $3" = "test --locked --manifest-path"
shift 4
test "$*" = "-p orcharness-kernel-engine-claude --test contract --test sdk_contract"
test -e "$ORCHARNESS_KERNEL_CLAUDE.sdk-ok""#,
        );
        assert!(run_with_cargo(engine, &program, data.path(), &cargo).is_err());
        assert!(!data.path().join(super::super::FILE).exists());
        std::fs::write(program.with_extension("sdk-ok"), "").unwrap();
        run_with_cargo(engine, &program, data.path(), &cargo).unwrap();
        assert_eq!(
            super::super::read(data.path()).unwrap(),
            [super::super::result_for("claude", "9.9.9".into()).unwrap()]
        );
    }

    #[test]
    fn acp_validation_probes_with_the_allowlisted_environment() {
        const TOKEN: &str = "CLOUDFLARE_API_TOKEN";
        if std::env::var(TOKEN).as_deref() != Ok("dummy") {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "compat::validation::runner::tests::acp_validation_probes_with_the_allowlisted_environment",
                ])
                .env(TOKEN, "dummy")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        let data = tempfile::tempdir().unwrap();
        let program = crate::programs::version::tests::fake(
            data.path(),
            "custom-launcher",
            // A prerelease gets through the version probe and stops before invoking Cargo.
            r#"test -z "${CLOUDFLARE_API_TOKEN+x}" || exit 1; echo 1.2.3-beta"#,
        );
        let engine = EngineChoice::parse("opencode").unwrap();
        assert_eq!(
            run(engine, &program, data.path()).unwrap_err(),
            "stable engine version expected"
        );
    }
}
