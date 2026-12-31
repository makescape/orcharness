//! How a stdio MCP server starts, one owner for every driver (CLI,
//! `orcharness-kernel-host`). Owner decision, 08/12/2026, as OpenCode does
//! (`packages/core/src/mcp/stdio.ts`): a plain process with the user's rights, no
//! sandbox, whatever declared it (the user's `mcp.json`, an agent's own file, a
//! trusted project, an orchestration package, `--mcp`, a driver). It gets the
//! daemon's whole environment plus its declared `env`, and works in the task's
//! folder. Its calls follow the user's MCP permission rules ([`crate::mcp_permissions`]).
//!
//! A server of an extension (`ServerSpec::package`) is somebody else's: it works in the copy the
//! user accepted, never in the task's folder, and gets [`BASE_VARIABLES`] and its own, not the
//! daemon's environment.
//!
//! A server the rules of an organization describe (`ServerSpec::imposed`) is the administrator's:
//! its program is the one they name, looked up nowhere, and its environment is theirs alone, `PATH`
//! and `HOME` included. It works in the task's folder, as another one.
/// For a daemon about to exit: the servers a stop left to end aside get their whole
/// shutdown sequence first ([`EXIT_CLEANUP_LIMIT`]).
pub use orcharness_kernel_mcp::finish_cleanups;
/// A server's name, for a driver that checks it at its border (`orcharness-kernel-host`).
pub use orcharness_kernel_mcp::valid_name as valid_server_name;
/// Remote servers' OAuth and statuses, for a host that keeps credentials and shows
/// them to a client.
pub use orcharness_kernel_mcp::{ClientServers, CredentialStore, LoginState, Registration, Status};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

/// How long an exiting daemon waits for [`finish_cleanups`]: one stdio server's whole
/// sequence (2 s of grace, 2 s after SIGTERM) and a margin.
pub const EXIT_CLEANUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(5);
use orcharness_kernel_mcp::{Launcher, ServerSpec};

/// What a server of an extension gets of the daemon's environment: enough to find a program, a
/// home and a language, nothing of what the user exported for their own tools.
const BASE_VARIABLES: [&str; 7] = [
    "PATH", "HOME", "TMPDIR", "LANG", "LANGUAGE", "LC_ALL", "LC_CTYPE",
];

/// The command of a stdio server, in `folder` (the task's; `None` leaves the
/// daemon's): what `orcharness-kernel-mcp` starts. An unknown program starts nothing.
pub fn stdio_server_command(spec: &ServerSpec, folder: Option<&Path>) -> Result<Command, String> {
    let argv = spec
        .command
        .as_deref()
        .filter(|argv| !argv.is_empty())
        .ok_or_else(|| format!("MCP server {}: no stdio command", spec.name))?;
    if spec.imposed {
        let mut command = Command::new(&argv[0]);
        command.args(&argv[1..]).env_clear();
        command.envs(spec.env.iter().map(|(name, value)| (name, value)));
        if let Some(folder) = folder {
            command.current_dir(folder);
        }
        return Ok(command);
    }
    let found = orcharness_kernel_sandbox::find_program(argv[0].as_ref()).ok_or_else(|| {
        format!(
            "MCP server {}: command not found \"{}\"",
            spec.name, argv[0]
        )
    })?;
    let mut command = Command::new(&found);
    command.args(&argv[1..]);
    if let Some(package) = &spec.package {
        // Found in an entry of the PATH relative to where this program runs, it is nobody's.
        let cwd = spec.cwd.as_ref().filter(|cwd| cwd.is_absolute());
        let (true, Some(cwd)) = (found.is_absolute(), cwd) else {
            return Err(format!(
                "MCP server {}: a path that is not absolute",
                spec.name
            ));
        };
        package_process(&mut command, cwd, (&package.root, &package.data), &spec.env);
        return Ok(command);
    }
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

/// Makes `command`, a program of an extension (a server, a hook), work in `cwd` with
/// [`BASE_VARIABLES`], its own `env` and the names of its two folders: its copy, then its data.
/// Nothing else of the daemon's environment reaches it.
pub(crate) fn package_process(
    command: &mut Command,
    cwd: &Path,
    (root, data): (&Path, &Path),
    env: &[(String, String)],
) {
    command.env_clear().current_dir(cwd);
    for name in BASE_VARIABLES {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command.envs(env.iter().map(|(name, value)| (name, value)));
    for name in ["PLUGIN_ROOT", "CLAUDE_PLUGIN_ROOT"] {
        command.env(name, root);
    }
    for name in ["PLUGIN_DATA", "CLAUDE_PLUGIN_DATA"] {
        command.env(name, data);
    }
}

/// The launcher a hub starts its stdio servers with, in `folder`: the task's
/// worktree, or the user's home for a check from the window.
pub fn stdio_launcher(folder: Option<PathBuf>) -> Launcher {
    Arc::new(move |spec: &ServerSpec| Ok(stdio_server_command(spec, folder.as_deref())?.into()))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// The server starts its own program in the given folder, with the daemon's
    /// environment untouched (HOME, PATH) plus its declared variables.
    #[test]
    fn a_stdio_server_gets_the_daemon_environment_its_env_and_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let script = "printf '%s|%s|%s|%s' \"$(pwd -P)\" \"$HOME\" \"$PATH\" \"$PROBE_TOKEN\"";
        let spec = ServerSpec::stdio("probe", vec!["sh".into(), "-c".into(), script.into()])
            .unwrap()
            .with_env(vec![("PROBE_TOKEN".into(), "given".into())])
            .unwrap();
        let mut command = stdio_server_command(&spec, Some(folder.as_path())).unwrap();
        let program = orcharness_kernel_sandbox::find_program("sh".as_ref()).unwrap();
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

    /// Not even `PATH`: what the administrator wrote is what runs.
    #[test]
    fn a_server_of_the_rules_gets_their_variables_alone() {
        let dir = tempfile::tempdir().unwrap();
        let folder = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let mut spec = ServerSpec::stdio("probe", vec!["/usr/bin/env".into()])
            .unwrap()
            .with_env(vec![("LEVEL".into(), "1".into())])
            .unwrap();
        spec.imposed = true;
        let mut command = stdio_server_command(&spec, Some(folder.as_path())).unwrap();
        assert_eq!(command.get_current_dir(), Some(folder.as_path()));
        let output = command.output().unwrap();
        assert_eq!(String::from_utf8_lossy(&output.stdout), "LEVEL=1\n");
    }

    #[test]
    fn an_unknown_program_starts_nothing() {
        let spec = ServerSpec::parse(r#"x=stdio:["orcharness-no-such-server-x"]"#).unwrap();
        let error = stdio_server_command(&spec, None).unwrap_err();
        assert!(error.contains("not found"), "{error}");
    }
}
