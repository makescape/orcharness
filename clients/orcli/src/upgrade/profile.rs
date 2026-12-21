//! Shared checks and local installation under the release updater's lock.
use super::{installed_version, later, program_name};
use crate::{install, update};
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub(crate) fn unknown_profile() -> String {
    tr!(
        "Unrecognized installation or retained data. Choose a separate ORCLI_HOME.",
        "Installation non reconnue ou données conservées. Choisissez un ORCLI_HOME distinct."
    )
    .to_owned()
}

fn retained_data(home: &Path) -> Result<bool, String> {
    for name in ["data", "bash-data", "history.jsonl", "last.json"] {
        let path = home.join(name);
        match fs::symlink_metadata(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => continue,
            Err(_) => return Err(unknown_profile()),
            Ok(meta) if meta.is_dir() => {
                if fs::read_dir(path)
                    .map_err(|_| unknown_profile())?
                    .next()
                    .is_some()
                {
                    return Ok(true);
                }
            }
            Ok(_) => return Ok(true),
        }
    }
    Ok(false)
}

/// A normal uninstall removes both version markers but intentionally retains the journals.
/// Check the actual binary, not the version of a process started before a concurrent install.
pub(crate) fn check_profile(
    home: &Path,
    version: &str,
    current: &str,
    automatic: bool,
) -> Result<Option<String>, String> {
    let program = home.join("bin").join(program_name());
    if program.is_symlink() {
        return Err(unknown_profile());
    }
    let existing = installed_version(&program);
    if let Some(installed) = existing.as_deref() {
        if update::crosses_series(version, installed) {
            return Err(update::series_refused(installed, version));
        }
        if automatic && later(installed, version) {
            return Err(trf!(
                "upgrade refused: installed orcli {installed} is newer than {version}",
                "mise à jour refusée : orcli {installed} est déjà installé et plus récent que {version}"
            ));
        }
    } else if (update::local_build(version)
        && program.try_exists().map_err(|_| unknown_profile())?)
        || (current.is_empty() && retained_data(home)?)
    {
        return Err(unknown_profile());
    }
    Ok(existing)
}

fn mismatched(version: &str) -> String {
    trf!(
        "Use the harness from the same workspace version as orcli {version}.",
        "Utilise le harness de la même version du workspace que orcli {version}."
    )
}

/// The shell and PowerShell scripts compile and stage the package. Only this process
/// switches the files, so an update from another terminal cannot interleave with it.
pub(crate) fn install_local(home: &Path, args: &[String]) -> Result<(), String> {
    let version = env!("CARGO_PKG_VERSION");
    let root = home.join("harness");
    let _lock = update::lock(&root)?;
    let current = update::active_version(&root, version)?;
    check_profile(home, version, &current, true)?;
    if update::older_build(version, &current) {
        return Err(unknown_profile());
    }
    let bin = home.join("bin");
    fs::create_dir_all(&bin).map_err(|e| e.to_string())?;
    let work = update::staging_dir(home, ".install.")?;
    let cli = work.path().join(program_name());
    fs::copy(std::env::current_exe().map_err(|e| e.to_string())?, &cli)
        .map_err(|e| e.to_string())?;
    let pid = std::process::id();
    let replace_cli = |pointer: Option<&Path>| {
        update::replace(
            &cli,
            &bin.join(program_name()),
            &bin.join(format!(".orcli.replaced.{pid}")),
            || {
                if let Some(pointer) = pointer {
                    fs::rename(pointer, root.join("current")).map_err(|e| e.to_string())?;
                }
                Ok(())
            },
        )
    };
    match args {
        [kind] if kind == "cli" => {
            if !current.is_empty() {
                let active = root.join(update::package_name(&current)?);
                crate::check_package(&active)?;
                let package = install::package(&active)?;
                if package.version.as_deref().and_then(|v| v.split('+').next()) != Some(version) {
                    return Err(mismatched(version));
                }
            }
            replace_cli(None)
        }
        #[cfg(unix)]
        [kind, path] if kind == "bash" => {
            if !current.is_empty() && current.split('+').next() != Some(version) {
                return Err(mismatched(version));
            }
            let staged = work.path().join(install::BASH_PROGRAM);
            fs::copy(path, &staged).map_err(|e| e.to_string())?;
            crate::check_package(&staged)?;
            let bash_version =
                |program: &Path| super::program_version(program, install::BASH_PROGRAM);
            if bash_version(&staged).as_deref() != Some(version) {
                return Err(mismatched(version));
            }
            let bash = bin.join(install::BASH_PROGRAM);
            if bash.is_symlink()
                || (bash.try_exists().map_err(|_| unknown_profile())?
                    && bash_version(&bash).is_none_or(|old| {
                        update::crosses_series(version, &old) || later(&old, version)
                    }))
            {
                return Err(unknown_profile());
            }
            update::replace(
                &staged,
                &bash,
                &bin.join(format!(".bash.replaced.{pid}")),
                || replace_cli(None),
            )
        }
        [kind, path] if kind == "kernel" => {
            let staged = Path::new(path);
            if staged.parent() != Some(&root)
                || staged.is_symlink()
                || !staged.is_dir()
                || !staged
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(".staging."))
            {
                return Err(unknown_profile());
            }
            crate::check_package(staged)?;
            let build = install::package(staged)?
                .version
                .ok_or_else(|| mismatched(version))?;
            if build.split('+').next() != Some(version) {
                return Err(mismatched(version));
            }
            let name = format!("{build}-local");
            let destination = root.join(update::package_name(&name)?);
            if destination.is_symlink()
                || (destination.try_exists().map_err(|_| unknown_profile())?
                    && (current != name
                        || install::package(&destination)?.version.as_deref()
                            != Some(build.as_str())))
            {
                return Err(unknown_profile());
            }
            let pointer = work.path().join("current.new");
            fs::write(&pointer, format!("{name}\n")).map_err(|e| e.to_string())?;
            update::replace(
                staged,
                &destination,
                &root.join(format!(".replaced.{pid}")),
                || replace_cli(Some(&pointer)),
            )
        }
        _ => Err(unknown_profile()),
    }
}
