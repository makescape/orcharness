//! The CLI maintained by its installer can differ from the retained release used by sessions.
use crate::engines::EngineChoice;
use crate::programs::{Choice, Program};
use std::path::Path;

pub(crate) fn for_update(
    engine: EngineChoice,
    choice: &Choice,
    data_dir: &Path,
) -> Result<Option<Program>, String> {
    with_cli(engine, choice, super::machine_program(engine), data_dir)
}

pub(crate) fn for_refresh(
    engine: EngineChoice,
    choice: &Choice,
    data_dir: &Path,
    read_version: impl FnOnce(&Path) -> Result<Option<String>, String>,
) -> Result<Option<Program>, String> {
    with_cli_reading(
        engine,
        choice,
        super::machine_program(engine),
        data_dir,
        read_version,
    )
}

fn with_cli(
    engine: EngineChoice,
    choice: &Choice,
    cli: Option<std::path::PathBuf>,
    data_dir: &Path,
) -> Result<Option<Program>, String> {
    with_cli_reading(engine, choice, cli, data_dir, |path| {
        crate::programs::version::read_engine(engine.id(), path, &data_dir.join("programs"), false)
    })
}

fn with_cli_reading(
    engine: EngineChoice,
    choice: &Choice,
    cli: Option<std::path::PathBuf>,
    data_dir: &Path,
    read_version: impl FnOnce(&Path) -> Result<Option<String>, String>,
) -> Result<Option<Program>, String> {
    let path = if choice.named {
        choice.machine.as_ref().map(|program| program.path.clone())
    } else {
        cli.or_else(|| choice.machine.as_ref().map(|program| program.path.clone()))
    };
    path.map(|path| {
        let version = read_version(&path)?;
        Ok(describe(engine, &path, data_dir, version))
    })
    .transpose()
}

#[cfg(all(test, unix))]
fn read(engine: EngineChoice, path: &Path, data_dir: &Path) -> Result<Program, String> {
    let version = crate::programs::version::read_engine(
        engine.id(),
        path,
        &data_dir.join("programs"),
        false,
    )?;
    Ok(describe(engine, path, data_dir, version))
}

fn describe(
    engine: EngineChoice,
    path: &Path,
    data_dir: &Path,
    version: Option<String>,
) -> Program {
    let compatibility = crate::compat::current(data_dir).manifest.resolve(
        engine.id(),
        engine.name(),
        version.as_deref(),
    );
    Program {
        path: path.to_path_buf(),
        version,
        compatibility,
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::programs::version::tests::fake;

    #[test]
    fn maintenance_reads_the_current_cli_instead_of_the_retained_release() {
        let dir = tempfile::tempdir().unwrap();
        let current = fake(dir.path(), "codex", "echo 'codex-cli 0.167.0'");
        let retained = fake(dir.path(), "retained", "echo 'codex-cli 0.164.0'");
        let engine = EngineChoice::parse("codex").unwrap();
        let pinned = read(engine, &retained, dir.path()).unwrap();
        let mut choice = Choice {
            engine: "codex",
            name: "Codex",
            source: crate::programs::Source::Machine,
            named: false,
            chosen: Some(pinned.clone()),
            machine: Some(pinned),
            managed: None,
            validated: "0.164.0",
            any_version: false,
        };
        let program = with_cli(engine, &choice, Some(current.clone()), dir.path())
            .unwrap()
            .unwrap();
        assert_eq!(program.version.as_deref(), Some("0.167.0"));
        assert_eq!(program.path, current);
        assert_eq!(
            super::super::latest::advisory(program.version.as_deref(), Some("0.167.0")),
            super::super::Advisory::Current
        );
        assert_eq!(choice.require().unwrap().0, retained);
        // An explicit engine override is still authoritative, and a missing CLI uses the retained install.
        assert_eq!(
            with_cli(engine, &choice, None, dir.path())
                .unwrap()
                .unwrap()
                .path,
            retained
        );
        choice.named = true;
        assert_eq!(
            with_cli(engine, &choice, Some(current), dir.path())
                .unwrap()
                .unwrap()
                .path,
            retained
        );
        assert!(read(engine, &dir.path().join("missing"), dir.path()).is_err());
    }
}
