//! The macOS sandbox of a Bash session: `sandbox-exec` with a Seatbelt profile
//! written for the run. It gives the guarantees of the Bubblewrap session
//! (`sandbox.rs`) as far as Seatbelt allows:
//!
//! - files: everything is denied, then the system is readable, then the roots
//!   that hold user data are denied again, contents and metadata (`/Users`, the
//!   per-user temporary folders `/private/var/folders`, `/private/tmp`,
//!   `/Volumes`, `$HOME` and the account's home wherever they are). Only the
//!   task paths come back: the workdir read-write (read-only in Plan), the
//!   skills folder and the kept outputs read-only, this binary readable, and two
//!   private folders of the run for `$TMPDIR` and `$HOME`. The parents of these
//!   paths answer `stat` only. Existing `.env` files are neither readable nor
//!   writable and Git metadata is read-only, as with Bubblewrap; the folders
//!   between the workdir and them cannot be renamed or removed, so that they
//!   stay under their rule;
//! - network: one TCP destination, the egress proxy's relay that the runner
//!   listens on (`127.0.0.1:<port>`); no other connection, no listening socket,
//!   no Unix socket, no DNS;
//! - services: no Mach service but the user database (`getpwuid`), the
//!   certificate checks (`trustd`, for HTTPS through an approved tunnel), the
//!   notification center and the system log. The keychain (`securityd`), the
//!   preferences daemon (which serves other applications' settings) and the
//!   pasteboard stay closed;
//! - processes: signals reach only the session's own processes, and only they
//!   can be inspected (`ps` cannot read another process's arguments or
//!   environment, such as the engine CLI's).
//!
//! What differs from Bubblewrap (also in bash/README.md): there is no pid,
//! network or mount namespace. Paths are the host's (`$TMPDIR` and `$HOME` are
//! the run's own folders, `/tmp` is not writable, there is no `/run/lh`); a
//! denied read fails with `Operation not permitted` instead of finding an empty
//! folder or an empty `.env`; a TCP server a command starts cannot be reached,
//! even from the sandbox (no private loopback); the session's processes are
//! ended through their process groups (`os::child_groups` and the groups the
//! runner recorded), so a process that leaves its group with `setsid` or
//! `setpgid` outlives the Stop and the end of the task; there are no cgroup
//! limits on CPU, memory or tasks, and no 1 GiB cap on the temporary folder.

use crate::os;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// Roots that hold user data, denied before the task paths come back.
const DENIED: &[&str] = &["/Users", "/private/var/folders", "/private/tmp", "/Volumes"];

/// Mach services a command may reach. Everything else, among them the keychain
/// (`com.apple.SecurityServer`, `com.apple.securityd.xpc`), the preferences
/// daemon and the pasteboard, is denied.
const MACH_SERVICES: &[&str] = &[
    "com.apple.system.opendirectoryd.libinfo",
    "com.apple.trustd",
    "com.apple.trustd.agent",
    "com.apple.system.notification_center",
    "com.apple.logd",
];

/// From the Kernel's profile (kernel/sandbox/src/seatbelt.rs): processes of the
/// same sandbox only, and no file change through `fcntl` (APFS compression in
/// place, extent transfer), which `file-write*` does not see.
const PROCESSES_AND_FCNTL: &str = "(deny process-info*)\n\
(allow process-info* (target same-sandbox))\n\
(deny sysctl-read (sysctl-name-prefix \"kern.proc.\") (sysctl-name-prefix \"kern.procargs\"))\n\
(deny system-fcntl (fcntl-command 80) (fcntl-command 110))\n";

/// What a session may reach.
pub struct Grants<'a> {
    pub workdir: &'a Path,
    pub skills: &'a Path,
    pub read_only: bool,
    /// The run's private `$TMPDIR` and `$HOME`.
    pub tmp: &'a Path,
    pub home: &'a Path,
    pub outputs: Option<&'a Path>,
    pub exe: &'a Path,
    /// The proxy relay on the host's loopback.
    pub port: u16,
    /// From `sandbox::project_guards`: `(path, true)` a `.env` to mask,
    /// `(path, false)` a `.git` kept read-only.
    pub guards: &'a [(PathBuf, bool)],
}

/// Each denied root, resolved as Seatbelt matches it (`/var` is
/// `/private/var`). A root that does not exist is denied where it would be.
pub fn denied_roots() -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = DENIED.iter().map(PathBuf::from).collect();
    roots.extend(std::env::var_os("HOME").map(PathBuf::from));
    roots.extend(os::account_home());
    let mut resolved: Vec<PathBuf> = roots
        .into_iter()
        .filter(|root| root.is_absolute() && root != Path::new("/"))
        .map(|root| resolve(&root))
        .collect();
    resolved.sort();
    resolved.dedup();
    resolved
}

/// The path, links resolved for its longest existing part.
fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut existing = path;
    while !existing.exists() {
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
    let mut found = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    found.extend(rest.iter().rev());
    found
}

/// Whether a session reads `path`: outside every denied root.
pub fn readable(path: &Path) -> bool {
    let path = resolve(path);
    !denied_roots().iter().any(|root| path.starts_with(root))
}

/// pnpm records the store path in node_modules. Its normal macOS default
/// points into the throwaway HOME and breaks the next turn's pnpm add.
/// A relative default in the run's private preferences follows the project
/// (also with --dir). Explicit workspace and command-line settings still win.
pub fn prepare_pnpm(home: &Path) -> std::io::Result<()> {
    let prefs = home.join("Library/Preferences/pnpm");
    std::fs::create_dir_all(&prefs)?;
    std::fs::write(
        prefs.join("config.yaml"),
        "storeDir: node_modules/.pnpm-store\n",
    )
}

/// Run inside the profile, after installing the optional MCP command. A spawn
/// search through denied home directories can give pnpm two Node versions
/// even though Bash itself only finds one. Keep the visible tools in order.
pub fn command_env(env: &mut Vec<(String, String)>) -> Result<(), String> {
    let path = env
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_else(|| "/usr/bin:/bin:/usr/sbin:/sbin".into());
    let visible: Vec<_> = path
        .split(':')
        .filter(|dir| Path::new(dir).is_absolute() && Path::new(dir).is_dir())
        .collect();
    if visible.is_empty() {
        return Err("no accessible directory in the sandbox PATH".into());
    }
    env.retain(|(key, _)| key != "PATH" && key != "XDG_RUNTIME_DIR");
    env.push(("PATH".into(), visible.join(":")));
    // pnpm's per-user locks use XDG_RUNTIME_DIR, otherwise the host /tmp.
    // Use the run's owner-only directory without granting access to /tmp.
    let tmp = std::env::var("TMPDIR").map_err(|e| format!("private TMPDIR: {e}"))?;
    env.push(("XDG_RUNTIME_DIR".into(), tmp));
    Ok(())
}

/// A path as a quoted Seatbelt string.
fn quoted(path: &Path) -> Result<String, String> {
    let text = path
        .to_str()
        .filter(|text| {
            !text
                .chars()
                .any(|c| c.is_control() || c == '"' || c == '\\')
        })
        .ok_or_else(|| {
            format!(
                "the macOS sandbox cannot name {} (quote, backslash or control character)",
                path.display()
            )
        })?;
    Ok(format!("\"{text}\""))
}

fn filter(kind: &str, paths: &[PathBuf]) -> Result<String, String> {
    paths
        .iter()
        .map(|path| Ok(format!("({kind} {})", quoted(path)?)))
        .collect::<Result<Vec<_>, String>>()
        .map(|rules| rules.join(" "))
}

/// The profile of one session. Seatbelt applies the last rule that matches.
pub fn profile(grants: &Grants) -> Result<String, String> {
    let canonical = |path: &Path| {
        path.canonicalize()
            .map_err(|error| format!("{}: {error}", path.display()))
    };
    let workdir = canonical(grants.workdir)?;
    let mut read = vec![canonical(grants.exe)?];
    if grants.skills.exists() {
        read.push(canonical(grants.skills)?);
    }
    if let Some(outputs) = grants.outputs {
        read.push(canonical(outputs)?);
    }
    let private = vec![canonical(grants.tmp)?, canonical(grants.home)?];
    let denied = denied_roots();
    // `stat` on the folders that lead to a granted path through a denied root.
    let mut ancestors: Vec<PathBuf> = read
        .iter()
        .chain(&private)
        .chain(std::iter::once(&workdir))
        .flat_map(|path| path.ancestors().skip(1).map(Path::to_path_buf))
        .filter(|ancestor| denied.iter().any(|root| ancestor.starts_with(root)))
        .collect();
    ancestors.sort();
    ancestors.dedup();
    let mut profile = String::from(
        "(version 1)\n(deny default)\n(allow process-exec)\n(allow process-fork)\n\
         (allow signal (target same-sandbox))\n(allow sysctl-read)\n",
    );
    profile += PROCESSES_AND_FCNTL;
    profile += "(allow file-read*)\n";
    profile += &format!("(deny file-read* {})\n", filter("subpath", &denied)?);
    if !ancestors.is_empty() {
        profile += &format!(
            "(allow file-read-metadata {})\n",
            filter("literal", &ancestors)?
        );
    }
    profile += &format!("(allow file-read* {})\n", filter("subpath", &read)?);
    profile += &format!(
        "(allow file-read* file-write* {})\n",
        filter("subpath", &private)?
    );
    let project = filter("subpath", std::slice::from_ref(&workdir))?;
    profile += &if grants.read_only {
        format!("(allow file-read* {project})\n")
    } else {
        format!("(allow file-read* file-write* {project})\n")
    };
    let secrets: Vec<PathBuf> = grants
        .guards
        .iter()
        .filter(|(_, secret)| *secret)
        .map(|(path, _)| path.clone())
        .collect();
    let git: Vec<PathBuf> = grants
        .guards
        .iter()
        .filter(|(_, secret)| !secret)
        .map(|(path, _)| path.clone())
        .collect();
    if !secrets.is_empty() {
        profile += &format!(
            "(deny file-read* file-write* {})\n",
            filter("literal", &secrets)?
        );
    }
    if !git.is_empty() {
        profile += &format!("(deny file-write* {})\n", filter("subpath", &git)?);
    }
    // A rename of a folder above a guarded path would carry it out of its rule.
    let mut between: Vec<PathBuf> = grants
        .guards
        .iter()
        .flat_map(|(path, _)| {
            path.ancestors()
                .skip(1)
                .take_while(|folder| folder.starts_with(&workdir) && *folder != workdir)
                .map(Path::to_path_buf)
                .collect::<Vec<_>>()
        })
        .collect();
    between.sort();
    between.dedup();
    if !between.is_empty() {
        profile += &format!(
            "(deny file-write-unlink {})\n",
            filter("literal", &between)?
        );
    }
    profile += "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") \
                (literal \"/dev/tty\") (subpath \"/dev/fd\"))\n";
    profile += &format!(
        "(allow network-outbound (remote ip \"localhost:{}\"))\n",
        grants.port
    );
    profile += &format!(
        "(allow mach-lookup {})\n",
        MACH_SERVICES
            .iter()
            .map(|name| format!("(global-name \"{name}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    profile += "(allow ipc-posix-shm-read* (ipc-posix-name \"apple.shm.notification_center\"))\n";
    Ok(profile)
}

/// `sandbox-exec` with `profile`, running `program` in a new session.
pub fn command(profile: &str, program: &Path) -> Command {
    let mut command = Command::new(SANDBOX_EXEC);
    command.arg("-p").arg(profile).arg(program);
    os::new_session(&mut command);
    command
}

/// Whether `sandbox-exec` applies a deny-by-default profile here.
pub fn probe() -> Result<(), String> {
    let profile = "(version 1)\n(deny default)\n(allow process-exec)\n(allow process-fork)\n\
                   (allow file-read*)\n(allow sysctl-read)\n";
    let ran = command(profile, Path::new("/usr/bin/true"))
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match ran {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!(
            "sandbox-exec (Seatbelt) refused a profile: {status}"
        )),
        Err(error) => Err(format!("sandbox-exec (Seatbelt) unavailable: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_roots_are_resolved_and_hold_the_home() {
        let roots = denied_roots();
        assert!(roots.contains(&PathBuf::from("/private/var/folders")));
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert!(roots.iter().any(|root| home.starts_with(root)));
        assert!(!readable(&home.join(".claude")));
        assert!(!readable(&std::env::temp_dir()));
        assert!(readable(Path::new("/usr/bin/true")));
        assert!(quoted(Path::new("/a\"b")).is_err());
    }

    #[test]
    fn command_path_uses_visible_tools_and_locks_use_the_run_directory() {
        let mut env = vec![
            ("PATH".into(), "/bin:.:/dev/null:/usr/bin::".into()),
            ("XDG_RUNTIME_DIR".into(), "/tmp".into()),
        ];
        command_env(&mut env).unwrap();
        assert_eq!(env.len(), 2);
        assert_eq!(env[0], ("PATH".into(), "/bin:/usr/bin".into()));
        assert_eq!(env[1].0, "XDG_RUNTIME_DIR");
        assert_eq!(Path::new(&env[1].1), std::env::temp_dir());
        assert!(command_env(&mut vec![("PATH".into(), ".:/dev/null".into())]).is_err());
    }

    #[test]
    fn seatbelt_applies_a_deny_by_default_profile() {
        probe().unwrap();
    }
}
