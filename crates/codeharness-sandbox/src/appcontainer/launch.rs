//! The launcher: the wrapped command a caller spawns, and the launcher process itself.

use crate::appcontainer::acl::{
    capability, fingerprint, grant, grant_error, parents, path_key, read_only,
    without_delete_child, ATTRIBUTES, MODIFY, READ,
};
use crate::appcontainer::job::spawn_and_wait;
use crate::appcontainer::profile::{container_name, INTERNET_CLIENT};
use crate::appcontainer::usage::{JOB_MEMORY_ENV, JOB_NAME_ENV};
use crate::{SandboxError, SandboxProfile, Services};
use std::ffi::{OsStr, OsString};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, CREATE_NO_WINDOW};

/// First argument of an executable used as its own launcher.
pub const LAUNCH_FLAG: &str = "--codeharness-sandbox-launch";
const LAUNCHER_FILE: &str = "codeharness-sandbox-launch.exe";
const LAUNCHER_ENV: &str = "CODEHARNESS_SANDBOX_LAUNCHER";

static SELF_LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// The launcher is this very executable: see [`crate::run_launcher_if_asked`].
pub(crate) fn use_self_as_launcher() {
    if let Ok(path) = std::env::current_exe() {
        let _ = SELF_LAUNCHER.set(path);
    }
}

/// Executable and leading arguments of the launcher: `CODEHARNESS_SANDBOX_LAUNCHER`,
/// the executable itself when it can launch, then the file beside it (or, for a
/// test binary in `target/debug/deps`, one level up).
fn launcher() -> Option<(PathBuf, Option<&'static str>)> {
    if let Some(path) = std::env::var_os(LAUNCHER_ENV).map(PathBuf::from) {
        return path.is_file().then_some((path, None));
    }
    if let Some(path) = SELF_LAUNCHER.get() {
        return Some((path.clone(), Some(LAUNCH_FLAG)));
    }
    let exe = std::env::current_exe().ok()?;
    exe.ancestors()
        .skip(1)
        .take(2)
        .map(|dir| dir.join(LAUNCHER_FILE))
        .find(|path| path.is_file())
        .map(|path| (path, None))
}

pub(crate) fn available() -> bool {
    launcher().is_some()
}

/// Builds `program args…` wrapped in the launcher, after granting the profile.
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    let (launcher, flag) = launcher().ok_or(SandboxError::Unsupported(
        "lanceur codeharness-sandbox-launch.exe introuvable",
    ))?;
    // An ACL grants existing paths: a family of names to come has no equivalent.
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "fichiers écrits par nom (writable_siblings) hors d'AppContainer seulement",
        ));
    }
    let resolve = |path: &PathBuf| {
        codeharness_platform::canonicalize(path).map_err(|_| SandboxError::Missing(path.clone()))
    };
    let writable = profile
        .writable
        .iter()
        .map(resolve)
        .collect::<Result<Vec<_>, _>>()?;
    let readable = profile
        .readable
        .iter()
        .map(resolve)
        .collect::<Result<Vec<_>, _>>()?;

    let write_sid = |path: &Path| {
        capability(&format!(
            "codeharness.write.{}",
            fingerprint(&path_key(path))
        ))
        .map_err(|e| grant_error(path, e))
    };
    let mut capabilities = Vec::new();
    if profile.services == Services::Engine {
        capabilities.push(INTERNET_CLIENT.to_owned());
    }
    let traverse = capability("codeharness.traverse").map_err(|e| grant_error(program, e))?;
    capabilities.push(traverse.clone());
    for path in &writable {
        let sid = write_sid(path.as_path())?;
        grant(path, &sid, MODIFY, true).map_err(|e| grant_error(path, e))?;
        capabilities.push(sid);
    }
    // Taken back from the capability of the writable root they are in, not from
    // the user: codeharness writes them after a card, git checks them out. A path that
    // does not exist yet has no DACL, and stays creatable (see AGENTS.md).
    let protected: Vec<PathBuf> = profile
        .write_denied
        .iter()
        .filter_map(|path| codeharness_platform::canonicalize(path).ok())
        .collect();
    for path in &protected {
        let Some(root) = writable
            .iter()
            .filter(|root| path.starts_with(root) && path != *root)
            .max_by_key(|root| root.as_os_str().len())
        else {
            continue;
        };
        let sid = write_sid(root.as_path())?;
        read_only(path, &sid, path.is_dir()).map_err(|e| grant_error(path, e))?;
        // Its folder could delete or rename it; one inside another protected path is
        // read-only already, and must not get the grant of its entries back.
        let folder = path.parent().filter(|folder| {
            !protected
                .iter()
                .any(|other| other != path && folder.starts_with(other))
        });
        if let Some(folder) = folder {
            without_delete_child(folder, &sid).map_err(|e| grant_error(folder, e))?;
        }
    }
    for path in &readable {
        let sid = capability(&format!(
            "codeharness.read.{}",
            fingerprint(&path_key(path))
        ))
        .map_err(|e| grant_error(path, e))?;
        match grant(path, &sid, READ, path.is_dir()) {
            // Program Files and the like: only their administrators may change
            // the DACL, and every AppContainer already reads them.
            Err(e) if e.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) => {}
            other => other.map_err(|e| grant_error(path, e))?,
        }
        capabilities.push(sid);
    }
    for parent in writable.iter().chain(&readable).flat_map(|p| parents(p)) {
        // Best effort: without it git refuses to run there, nothing more.
        let _ = grant(&parent, &traverse, ATTRIBUTES, false);
    }

    let name = container_name(&writable, profile.services);

    let mut command = Command::new(launcher);
    command.args(flag);
    command.arg("--container").arg(name);
    // SAFETY: plain query of the current process.
    command
        .arg("--parent")
        .arg(unsafe { GetCurrentProcessId() }.to_string());
    for sid in capabilities {
        command.arg("--capability").arg(sid);
    }
    command.arg("--").arg(program).args(args);
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// `program args…` with the user's rights: same launcher, so the same job and
/// the same death with its parent, but no AppContainer.
pub(crate) fn unconfined_command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
) -> Result<Command, SandboxError> {
    let (launcher, flag) = launcher().ok_or(SandboxError::Unsupported(
        "lanceur codeharness-sandbox-launch.exe introuvable",
    ))?;
    let mut command = Command::new(launcher);
    command.args(flag);
    command.arg("--unconfined");
    // SAFETY: plain query of the current process.
    command
        .arg("--parent")
        .arg(unsafe { GetCurrentProcessId() }.to_string());
    command.arg("--").arg(program).args(args);
    command.creation_flags(CREATE_NO_WINDOW);
    Ok(command)
}

/// Puts `command`'s user data in `dir`: HOME and its Windows relatives, without
/// which a child looks for them in the user's profile, out of its reach.
pub(crate) fn set_home(command: &mut Command, home: &Path, temporary: &Path) {
    for name in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA"] {
        command.env(name, home);
    }
    for name in ["TEMP", "TMP"] {
        command.env(name, temporary);
    }
    // Looking for a repository, git compares the volume of every parent and dies
    // on the first it cannot `stat`. That is any folder under `C:\Users`, which
    // no grant can fix: only its administrators may change its DACL.
    command.env("GIT_DISCOVERY_ACROSS_FILESYSTEM", "1");
}

pub(crate) struct Launch {
    /// `None`: the child keeps the rights of the launcher.
    pub(crate) container: Option<String>,
    pub(crate) parent: u32,
    pub(crate) capabilities: Vec<String>,
    pub(crate) program: Vec<OsString>,
    /// Name the caller opens the job by, and its memory cap (`usage::limit_job`).
    pub(crate) job_name: Option<OsString>,
    pub(crate) job_memory: Option<usize>,
}

pub(crate) fn parse(arguments: impl Iterator<Item = OsString>) -> Option<Launch> {
    let mut arguments = arguments;
    let (mut container, mut parent, mut capabilities) = (None, None, Vec::new());
    let mut unconfined = false;
    loop {
        let flag = arguments.next()?;
        match flag.to_str()? {
            "--container" => container = Some(arguments.next()?.into_string().ok()?),
            "--unconfined" => unconfined = true,
            "--parent" => parent = arguments.next()?.to_str()?.parse().ok(),
            "--capability" => capabilities.push(arguments.next()?.into_string().ok()?),
            "--" => break,
            _ => return None,
        }
    }
    let program: Vec<OsString> = arguments.collect();
    // One or the other, said out loud: a forgotten name must not mean no sandbox.
    if container.is_some() == unconfined {
        return None;
    }
    (!program.is_empty()).then_some(Launch {
        container,
        parent: parent?,
        capabilities,
        program,
        job_name: None,
        job_memory: None,
    })
}

/// Runs the launcher and returns the exit code of the child. Dying, by any
/// means, closes the job and with it every process of the tree.
pub fn launch(arguments: impl Iterator<Item = OsString>) -> u32 {
    let Some(mut launch) = parse(arguments) else {
        eprintln!("codeharness-sandbox-launch : arguments invalides");
        return 125;
    };
    // Meant for the launcher only: the child inherits its environment.
    launch.job_name = std::env::var_os(JOB_NAME_ENV);
    let memory = std::env::var_os(JOB_MEMORY_ENV);
    std::env::remove_var(JOB_NAME_ENV);
    std::env::remove_var(JOB_MEMORY_ENV);
    if let Some(memory) = memory {
        match memory.to_str().and_then(|m| m.parse().ok()) {
            Some(bytes) => launch.job_memory = Some(bytes),
            // A cap asked for and not understood must not mean no cap.
            None => {
                eprintln!("codeharness-sandbox-launch : plafond mémoire illisible {memory:?}");
                return 125;
            }
        }
    }
    match spawn_and_wait(&launch) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("codeharness-sandbox-launch : {error}");
            125
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_launch_names_its_container_or_says_it_has_none() {
        let args = |list: &[&str]| {
            list.iter()
                .map(OsString::from)
                .collect::<Vec<_>>()
                .into_iter()
        };
        let confined = parse(args(&["--container", "c", "--parent", "1", "--", "a"])).unwrap();
        assert_eq!(confined.container.as_deref(), Some("c"));
        let free = parse(args(&["--unconfined", "--parent", "1", "--", "a"])).unwrap();
        assert_eq!(free.container, None);
        assert!(parse(args(&["--parent", "1", "--", "a"])).is_none());
        let both = [
            "--unconfined",
            "--container",
            "c",
            "--parent",
            "1",
            "--",
            "a",
        ];
        assert!(parse(args(&both)).is_none());
    }
}
