//! A bounded, shared runner for the exact suite declared by a driver.
use crate::engines::EngineChoice;
use std::path::Path;

#[cfg(unix)]
pub fn run(engine: EngineChoice, program: &Path, data: &Path) -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    let contract = engine.contract().ok_or_else(|| {
        format!(
            "{} ne déclare pas de contrat de validation locale",
            engine.name()
        )
    })?;
    let program_env = engine
        .program_env()
        .ok_or("programme du moteur non déclaré")?;
    let program = std::fs::canonicalize(program).map_err(|e| e.to_string())?;
    let scratch = tempfile::tempdir().map_err(|e| e.to_string())?;
    let before = std::fs::metadata(&program).map_err(|e| e.to_string())?;
    let read_version =
        || crate::programs::version::read_engine(engine.id(), &program, scratch.path(), false);
    let found = read_version()?.ok_or("version du moteur illisible")?;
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
        .env("TERMORCHARNESS_CONTRACT_REQUIRED", "1")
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
            return Err(
                "contrat interrompu après 5 minutes ; aucune validation enregistrée".into(),
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    if !status.success() {
        return Err("contrat du moteur en échec ; aucune validation enregistrée".into());
    }
    let after = std::fs::metadata(&program).map_err(|e| e.to_string())?;
    if before.len() != after.len()
        || before.modified().ok() != after.modified().ok()
        || read_version()?.as_deref() != Some(&found)
    {
        return Err("le programme a changé pendant les tests ; recommencer la validation".into());
    }
    super::save(data, result)?;
    println!(
        "{} {found} validé pour {} ; résultat enregistré dans {}",
        engine.name(),
        super::platform(),
        data.join(super::FILE).display()
    );
    Ok(())
}

#[cfg(not(unix))]
pub fn run(_engine: EngineChoice, _program: &Path, _data: &Path) -> Result<(), String> {
    Err("les suites de contrat des moteurs doivent encore être portées sur cette plateforme".into())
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
            "version stable du moteur attendue"
        );
    }
}
