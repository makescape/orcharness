//! How a stdio MCP server starts, one owner for every driver (CLI,
//! `termorcharness-host`). Owner decision, 08/12/2026, as OpenCode does
//! (`packages/core/src/mcp/stdio.ts`): a plain process with the user's rights, no
//! sandbox, whatever declared it (the user's `mcp.json`, an agent's own file, a
//! trusted project, an orchestration package, `--mcp`, a driver). It gets the
//! daemon's whole environment plus its declared `env`, and works in the task's
//! folder. Its calls follow the user's MCP permission rules ([`crate::mcp_permissions`]).
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
/// For a daemon about to exit: the servers a stop left to end aside get their whole
/// shutdown sequence first ([`EXIT_CLEANUP_LIMIT`]).
pub use termorcharness_mcp::finish_cleanups;
/// A server's name, for a driver that checks it at its border (`termorcharness-host`).
pub use termorcharness_mcp::valid_name as valid_server_name;
/// Remote servers' OAuth and statuses, for a host that keeps credentials and shows
/// them to a client.
pub use termorcharness_mcp::{CredentialStore, LoginState, Registration, Status};

/// How long an exiting daemon waits for [`finish_cleanups`]: one stdio server's whole
/// sequence (2 s of grace, 2 s after SIGTERM) and a margin.
pub const EXIT_CLEANUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
use termorcharness_mcp::{Launcher, ServerSpec};

/// The command of a stdio server, in `folder` (the task's; `None` leaves the
/// daemon's): what `termorcharness-mcp` starts. An unknown program starts nothing.
pub fn stdio_server_command(spec: &ServerSpec, folder: Option<&Path>) -> Result<Command, String> {
    let argv = spec
        .command
        .as_deref()
        .filter(|argv| !argv.is_empty())
        .ok_or_else(|| format!("serveur MCP {} : pas de commande stdio", spec.name))?;
    let found = termorcharness_sandbox::find_program(argv[0].as_ref()).ok_or_else(|| {
        format!(
            "serveur MCP {} : commande introuvable « {} »",
            spec.name, argv[0]
        )
    })?;
    let mut command = Command::new(found);
    command.args(&argv[1..]);
    // The daemon's environment is inherited whole: the harness puts no secret of its
    // own there (the engines' credentials go to their child only).
    command.envs(spec.env.iter().map(|(name, value)| (name, value)));
    // Its own `cwd` (OpenCode's), relative to the folder or absolute; else the folder.
    let dir = match (folder, &spec.cwd) {
        (Some(folder), Some(cwd)) => Some(folder.join(cwd)),
        (None, Some(cwd)) => Some(cwd.clone()),
        (folder, None) => folder.map(Path::to_path_buf),
    };
    if let Some(dir) = dir {
        command.current_dir(dir);
    }
    Ok(command)
}

/// The launcher a hub starts its stdio servers with, in `folder`: the task's
/// worktree, or the user's home for a check from the window.
pub fn stdio_launcher(folder: Option<PathBuf>) -> Launcher {
    Arc::new(move |spec: &ServerSpec| stdio_server_command(spec, folder.as_deref()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The server starts its own program in the given folder, with the daemon's
    /// environment untouched (HOME, PATH) plus its declared variables.
    #[test]
    fn a_stdio_server_gets_the_daemon_environment_its_env_and_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = termorcharness_platform::canonicalize(dir.path()).unwrap();
        let script = "printf '%s|%s|%s|%s' \"$(pwd -P)\" \"$HOME\" \"$PATH\" \"$PROBE_TOKEN\"";
        let spec = ServerSpec::stdio("probe", vec!["sh".into(), "-c".into(), script.into()])
            .unwrap()
            .with_env(vec![("PROBE_TOKEN".into(), "given".into())])
            .unwrap();
        let mut command = stdio_server_command(&spec, Some(folder.as_path())).unwrap();
        let program = termorcharness_sandbox::find_program("sh".as_ref()).unwrap();
        assert_eq!(command.get_program(), program.as_os_str());
        let output = command.output().unwrap();
        assert!(output.status.success());
        let expected = format!(
            "{}|{}|{}|given",
            folder.display(),
            std::env::var("HOME").unwrap(),
            std::env::var("PATH").unwrap()
        );
        assert_eq!(String::from_utf8_lossy(&output.stdout), expected);
    }

    #[test]
    fn an_unknown_program_starts_nothing() {
        let spec = ServerSpec::parse(r#"x=stdio:["termorcharness-no-such-server-x"]"#).unwrap();
        let error = stdio_server_command(&spec, None).unwrap_err();
        assert!(error.contains("introuvable"), "{error}");
    }
}
