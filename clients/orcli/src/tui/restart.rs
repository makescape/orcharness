//! Relaunch the interactive client after returning the terminal and detaching from the daemon.
use super::app::App;
use crate::Options;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(crate) const DRAFT: &str = "ORCLI_RESTART_DRAFT";
const PREFIX: &str = ".restart-";

fn folder(app: &App) -> io::Result<&Path> {
    app.settings
        .history
        .as_deref()
        .and_then(Path::parent)
        .ok_or_else(|| io::Error::other(tr!("No state folder", "Dossier d’état introuvable")))
}

/// Keep a private file even if exec fails. Only its random name crosses the process boundary.
pub(super) fn save(app: &App, text: &str) -> io::Result<PathBuf> {
    let dir = folder(app)?;
    std::fs::create_dir_all(dir)?;
    // NamedTempFile creates the file exclusively with mode 0600 on Unix.
    let mut file = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(20)
        .tempfile_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.as_file().sync_all()?;
    file.into_temp_path().keep().map_err(|error| error.error)
}

fn valid_name(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .is_some_and(|id| id.len() == 20 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
}

pub(crate) fn report_saved(name: &str) {
    if !valid_name(name) {
        return;
    }
    let path = match crate::install::home() {
        Ok(home) => home.join(name),
        Err(error) => {
            eprintln!(
                "{}",
                trf!(
                    "{error}. Look for your draft {name} in the orcli state folder.",
                    "{error}. Cherche ton brouillon {name} dans le dossier d’état d’orcli."
                )
            );
            return;
        }
    };
    if !matches!(path.try_exists(), Ok(false)) {
        let path = path.display();
        eprintln!(
            "{}",
            trf!("Your draft is in {path}.", "Ton brouillon est dans {path}.")
        );
    }
}

pub(super) fn receive(app: &mut App, name: &str) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let path = folder(app)?.join(name);
    if !std::fs::symlink_metadata(&path)?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    app.editor.set(std::fs::read_to_string(&path)?);
    app.restart_draft = Some(path);
    Ok(())
}

pub(super) fn after_draw(app: &mut App, drawn: io::Result<()>) -> Result<(), String> {
    drawn.map_err(|e| trf!("terminal: {e}", "terminal : {e}"))?;
    if let Some(path) = app.restart_draft.take() {
        std::fs::remove_file(path).map_err(|error| {
            trf!(
                "Couldn't remove the restart draft: {error}",
                "Impossible de supprimer le brouillon de redémarrage : {error}"
            )
        })?;
    }
    Ok(())
}

/// Rebuild the invocation from the session on screen. Replaying the original
/// arguments could fork again, pick another conversation with --last, or
/// restore a prompt that has already been sent.
pub(super) fn command(program: &Path, options: &Options, app: &App) -> io::Result<Command> {
    let mut next = Command::new(program);
    // A taskless restart can change directories. Keep relative daemon and draft paths
    // anchored to the process that chose them.
    let base = if app.task.is_none() && options.ssh.is_none() {
        next.arg("--cd").arg(&app.settings.folder);
        let here = std::env::current_dir()?;
        if let Some(home) = std::env::var_os("ORCLI_HOME").filter(|home| !home.is_empty()) {
            next.env("ORCLI_HOME", here.join(home));
        }
        here
    } else {
        PathBuf::new()
    };
    if let Some(path) = crate::requested_harness(options).filter(|_| options.ssh.is_none()) {
        next.arg("--harness").arg(if path.components().count() > 1 {
            base.join(path)
        } else {
            path
        });
    }
    if let Some(data) = &options.data {
        next.arg("--data").arg(base.join(data));
    }
    if let Some(host) = &options.ssh {
        next.arg("--ssh").arg(host);
    }
    if let Some(profile) = &options.profile {
        next.arg("--profile").arg(profile);
    }
    if options.debug {
        next.arg("--debug");
    }
    if app.settings.workers {
        next.arg("--workers");
    }
    if app.code_mode() {
        next.arg("--code-mode");
    }
    next.args(["--lang", tr!("en", "fr")]);
    next.arg("--mode").arg(&app.settings.mode);
    if let Some(id) = &app.task {
        // The journal resolves the engine, account, placement and extra directories.
        next.arg("--session").arg(id);
    } else {
        for (flag, value) in [
            ("--engine", app.settings.engine.as_deref()),
            ("--model", app.settings.model.as_deref()),
            (
                "--effort",
                app.settings
                    .effort
                    .as_deref()
                    .filter(|v| crate::EFFORTS.contains(v)),
            ),
            ("--placement", app.settings.placement.as_deref()),
        ] {
            if let Some(value) = value {
                next.args([flag, value]);
            }
        }
        for directory in &app.extra_directories {
            next.arg("--add-dir").arg(directory);
        }
    }
    next.env_remove(DRAFT);
    if let Some(path) = &app.restart_draft {
        next.env(DRAFT, path.file_name().expect("private draft file"));
    }
    Ok(next)
}

pub(super) fn launch(command: io::Result<Command>, draft: Option<&Path>) -> Result<(), String> {
    let failed = |error: std::io::Error| {
        if let Some(path) = draft {
            let path = path.display();
            return trf!(
                "Couldn't restart orcli: {error}. Your draft is in {path}.",
                "Impossible de redémarrer orcli : {error}. Ton brouillon est dans {path}."
            );
        }
        trf!(
            "Couldn't restart orcli: {error}",
            "Impossible de redémarrer orcli : {error}"
        )
    };
    let mut command = command.map_err(failed)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(failed(command.exec()))
    }
    #[cfg(not(unix))]
    {
        // Windows cannot replace the running process. Hold the foreground until
        // the new client exits so the shell cannot read the same keyboard.
        let status = command.status().map_err(failed)?;
        std::process::exit(status.code().unwrap_or(1));
    }
}
