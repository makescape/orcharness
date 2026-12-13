//! A bounded, shared runner for the exact suite declared by a driver.
use crate::engines::EngineChoice;
use std::path::Path;

#[cfg(unix)]
/// Runs the selected engine's offline contract against a candidate executable.
pub fn run(engine: EngineChoice, program: &Path, data: &Path) -> Result<(), String> {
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
        || crate::programs::version::read_engine(engine.id(), &program, scratch.path(), false);
    let found = read_version()?.ok_or("engine version unreadable")?;
    let result = super::result_for(engine.id(), found.clone())?;
    let mut child = Command::new("cargo")
        .args(["test", "--locked", "--manifest-path"])
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml"))
        .args(["-p", contract.package, "--test", contract.suite])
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
