//! Relaunch the interactive client after returning the terminal and detaching from the daemon.
use super::app::App;
use crate::Options;
use std::path::Path;
use std::process::Command;

/// Rebuild the invocation from the session on screen. The working directory already
/// reflects --cd. Replaying the original arguments could fork again, pick another
/// conversation with --last, or restore a prompt that has already been sent.
pub(super) fn command(program: &Path, options: &Options, app: &App) -> Command {
    let mut next = Command::new(program);
    if let Some(path) = &options.harness {
        next.arg("--harness").arg(path);
    }
    if let Some(data) = &options.data {
        next.arg("--data").arg(data);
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
    next
}

pub(super) fn launch(mut command: Command) -> Result<(), String> {
    let failed = |error: std::io::Error| {
        trf!(
            "Couldn't restart orcli: {error}",
            "Impossible de redémarrer orcli : {error}"
        )
    };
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
