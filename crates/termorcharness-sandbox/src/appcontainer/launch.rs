//! The launcher: the wrapped command a caller spawns, and the launcher process itself.

use crate::appcontainer::acl::{
    capability, deny_held, fingerprint, grant, grant_error, hold_acls, parents, path_key,
    read_only, without_delete_child, SavedDacl, ATTRIBUTES, DELETE, DELETE_CHILD, MODIFY, READ,
    WRITE,
};
use crate::appcontainer::job::spawn_and_wait;
use crate::appcontainer::profile::{container_name, INTERNET_CLIENT};
use crate::appcontainer::usage::{JOB_MEMORY_ENV, JOB_NAME_ENV};
use crate::windows_guard::{git_denials, Denial, Kind, Taken};
use crate::{SandboxError, SandboxProfile, Services};
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;
use windows_sys::Win32::System::Threading::{GetCurrentProcessId, CREATE_NO_WINDOW};

/// First argument of an executable used as its own launcher.
pub const LAUNCH_FLAG: &str = "--termorcharness-sandbox-launch";
const LAUNCHER_FILE: &str = "termorcharness-sandbox-launch.exe";
const LAUNCHER_ENV: &str = "TERMORCHARNESS_SANDBOX_LAUNCHER";

static SELF_LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// The launcher is this very executable: see [`crate::run_launcher_if_asked`].
pub(crate) fn use_self_as_launcher() {
    if let Ok(path) = std::env::current_exe() {
        let _ = SELF_LAUNCHER.set(path);
    }
}

/// Executable and leading arguments of the launcher: `TERMORCHARNESS_SANDBOX_LAUNCHER`,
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

/// The launcher [`available`] finds, for the precondition check of the experimental
/// `sandbox.windows_guard` (`windows_guard.rs`): read only.
pub(crate) fn launcher_path() -> Option<PathBuf> {
    launcher().map(|(path, _)| path)
}

/// Builds `program args…` wrapped in the launcher, after granting the profile.
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    let (launcher, flag) = launcher().ok_or(SandboxError::Unsupported(
        "lanceur termorcharness-sandbox-launch.exe introuvable",
    ))?;
    // An ACL grants existing paths: a family of names to come has no equivalent.
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "fichiers écrits par nom (writable_siblings) hors d'AppContainer seulement",
        ));
    }
    let resolve = |path: &PathBuf| {
        termorcharness_platform::canonicalize(path).map_err(|_| SandboxError::Missing(path.clone()))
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
            "termorcharness.write.{}",
            fingerprint(&path_key(path))
        ))
        .map_err(|e| grant_error(path, e))
    };
    let mut capabilities = Vec::new();
    if profile.services == Services::Engine {
        capabilities.push(INTERNET_CLIENT.to_owned());
    }
    let traverse = capability("termorcharness.traverse").map_err(|e| grant_error(program, e))?;
    capabilities.push(traverse.clone());
    for path in &writable {
        let sid = write_sid(path.as_path())?;
        grant(path, &sid, MODIFY, true).map_err(|e| grant_error(path, e))?;
        capabilities.push(sid);
    }
    // Taken back from the capability of the writable root they are in, not from
    // the user: termorcharness writes them after a card, git checks them out. A path that
    // does not exist yet has no DACL, and stays creatable (see AGENTS.md).
    // `git_protected` is applied only under the experimental `sandbox.windows_guard`,
    // after this loop; by default it is not, as before (SECURITY.md).
    let protected: Vec<PathBuf> = profile
        .write_denied
        .iter()
        .filter_map(|path| termorcharness_platform::canonicalize(path).ok())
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
    // The one place `sandbox.windows_guard` changes a launch: off, nothing here runs.
    if profile.windows_guard {
        guard_git(&profile.git_protected, &writable, &write_sid)?;
    }
    for path in &readable {
        let sid = capability(&format!(
            "termorcharness.read.{}",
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

/// Experimental `sandbox.windows_guard`, never executed: the denials of
/// [`git_denials`] for each root of `roots` that lies in a writable root, refused to
/// that writable root's capability, as `write_denied` is. The user, and git run by the
/// host or the user's tools, keep their rights.
///
/// Everything is decided before anything is written. Each entry's kind is checked by
/// name, without following it, before the DACLs are written by name
/// (`SetNamedSecurityInfoW`, which follows links), as for the other protected paths: a
/// process already holding the capability (a job of the same task, another kernel of
/// the same worktree) that swaps an entry for a reparse point in between sends the
/// denial to its target and leaves the entry unguarded.
///
/// One transaction under the ACL lock of this process (`hold_acls`), from the decision
/// to the rollback: no other launch of this host writes an ACL in between. Two hosts on
/// one machine are not serialized. A path is kept for rollback only when this call
/// really wrote its DACL; a write that fails puts back the DACL of every such path, the
/// failing one included, and fails the launch. A denial that succeeded stays on its
/// file after the kernel, and after the flag is turned off (windows.md).
fn guard_git(
    roots: &[PathBuf],
    writable: &[PathBuf],
    write_sid: &dyn Fn(&Path) -> Result<String, SandboxError>,
) -> Result<(), SandboxError> {
    let held = hold_acls();
    let mut planned = Vec::new();
    for root in roots {
        // As on Linux: a root that does not resolve, or that no writable root holds,
        // is read-only to the child already.
        let Ok(root) = termorcharness_platform::canonicalize(root) else {
            continue;
        };
        let Some(owner) = writable
            .iter()
            .filter(|owner| root.starts_with(owner))
            .max_by_key(|owner| owner.as_os_str().len())
        else {
            continue;
        };
        let sid = write_sid(owner)?;
        let denials = git_denials(true, &root, kind_of).map_err(|e| guard_error(&root, e))?;
        planned.extend(denials.into_iter().map(|denial| (denial, sid.clone())));
    }
    let mut changed: Vec<SavedDacl> = Vec::new();
    for (Denial { path, taken }, sid) in planned {
        let (mask, inherit) = match taken {
            Taken::Changes { inherit } => (WRITE, inherit),
            Taken::Removal => (DELETE | DELETE_CHILD, false),
            Taken::ChildRemoval => (DELETE_CHILD, false),
        };
        let written = SavedDacl::read(&held, &path).and_then(|saved| {
            match deny_held(&held, &path, &sid, mask, inherit) {
                Ok(true) => changed.push(saved),
                Ok(false) => {}
                // A write that failed half-way may have changed something: put it back too.
                Err(error) => {
                    changed.push(saved);
                    return Err(error);
                }
            }
            Ok(())
        });
        if let Err(error) = written {
            let undone: Vec<String> = changed
                .iter()
                .rev()
                .filter_map(|saved| saved.restore(&held).err())
                .map(|e| e.to_string())
                .collect();
            let rollback = match undone.is_empty() {
                true => "les refus déjà posés par ce lancement ont été retirés".to_owned(),
                false => format!(
                    "retrait incomplet des refus déjà posés ({}) : voir docs/agents/windows.md",
                    undone.join(" ; ")
                ),
            };
            return Err(SandboxError::Grant(
                path,
                format!("protection du .git (sandbox.windows_guard) : {error} ; {rollback}"),
            ));
        }
    }
    Ok(())
}

fn guard_error(path: &Path, error: io::Error) -> SandboxError {
    SandboxError::Grant(
        path.to_path_buf(),
        format!("protection du .git (sandbox.windows_guard) : {error} ; rien n'a été posé"),
    )
}

/// What `path` is, a link or any other reparse point (junction, cloud file) not
/// followed: `None` when absent.
fn kind_of(path: &Path) -> io::Result<Option<Kind>> {
    use std::os::windows::fs::MetadataExt;
    /// `FILE_ATTRIBUTE_REPARSE_POINT`, of a feature of windows-sys this crate does not take.
    const REPARSE_POINT: u32 = 0x0000_0400;
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(if metadata.file_attributes() & REPARSE_POINT != 0 {
        Kind::Link
    } else if metadata.is_dir() {
        Kind::Directory
    } else if metadata.is_file() {
        Kind::File
    } else {
        Kind::Other
    }))
}

/// `program args…` with the user's rights: same launcher, so the same job and
/// the same death with its parent, but no AppContainer.
pub(crate) fn unconfined_command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
) -> Result<Command, SandboxError> {
    let (launcher, flag) = launcher().ok_or(SandboxError::Unsupported(
        "lanceur termorcharness-sandbox-launch.exe introuvable",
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
        eprintln!("termorcharness-sandbox-launch : arguments invalides");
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
                eprintln!("termorcharness-sandbox-launch : plafond mémoire illisible {memory:?}");
                return 125;
            }
        }
    }
    match spawn_and_wait(&launch) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("termorcharness-sandbox-launch : {error}");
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
