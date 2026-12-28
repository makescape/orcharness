//! The macOS sandbox of a Bash session: `sandbox-exec` with a Seatbelt profile
//! written for the run. It gives the guarantees of the Bubblewrap session
//! (`sandbox.rs`) as far as Seatbelt allows:
//!
//! - files: everything is denied, then the system is readable, then the roots
//!   that hold user data are denied again, contents and metadata (`/Users`, the
//!   per-user temporary folders `/private/var/folders`, `/private/tmp`,
//!   `/Volumes`, `$HOME` and the account's home wherever they are). Only the
//!   task paths come back: the workdir read-write (read-only in Plan), the
//!   skills folder, the kept outputs and the repository of a linked Git worktree
//!   read-only, this binary readable, and two
//!   private folders of the run for `$TMPDIR` and `$HOME`. The parents of these
//!   paths answer `stat` only. Existing `.env` files are neither readable nor
//!   writable and Git metadata is read-only, as with Bubblewrap; the folders
//!   between the workdir and them cannot be renamed or removed, so that they
//!   stay under their rule;
//! - network: the egress proxy's relay that the runner listens on
//!   (`127.0.0.1:<port>`) and, outside Plan, TCP servers of the session's own on this
//!   Mac's addresses, less the ports other programs had taken (`loopback`); Unix sockets
//!   beneath the folders the session writes, less those a host service holds there; no
//!   other connection, no UDP, no DNS;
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
//! folder or an empty `.env`; the loopback is this Mac's: a server that a command starts
//! can be reached by the Mac's other programs and, bound to every address, by its
//! network, and a service started after the ports were read can be reached by the
//! session; the session's processes are ended through their process groups (`os::child_groups` and the groups the
//! runner recorded), so a process that leaves its group with `setsid` or
//! `setpgid` outlives the Stop and the end of the task; there are no cgroup
//! limits on CPU, memory or tasks, and no 1 GiB cap on the temporary folder.

use crate::os;
use std::io::ErrorKind;
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";
/// A refusal comes at once; a port left open answers or refuses by itself within this.
const LEAK_TIMEOUT: Duration = Duration::from_millis(500);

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
    // File watchers (`node --watch`): the events of a folder that cannot be read never come.
    "com.apple.FSEvents",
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
    /// The session's package caches, writable as `tmp` and `home` are.
    pub cache: Option<&'a Path>,
    /// What the sub-agents did in their copies of the repository, read-only.
    pub copies: Option<&'a Path>,
    /// The additional folders of the session, read-only.
    pub folders: &'a [PathBuf],
    pub outputs: Option<&'a Path>,
    pub exe: &'a Path,
    /// The proxy relay on the host's loopback.
    pub port: u16,
    /// The ports the session's localhost leaves out, never the relay's; `None`: no localhost.
    pub loopback: Option<&'a [u16]>,
    /// `(path, true)`: a `.env` (`guards::Guards`) or a host service's socket to mask;
    /// `(path, false)`: a `.git` kept read-only.
    pub guards: &'a [(PathBuf, bool)],
    /// The Git repository of a linked worktree, read-only.
    pub repository: Option<&'a Path>,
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

/// Run inside the profile. A spawn search through denied home directories can give pnpm two
/// Node versions even though Bash itself only finds one. Keep the visible tools in order.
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

/// Scripts in place of two programs (`sandbox::install`). The system's `nohup` asks to leave the
/// login session, which is refused: it runs nothing. Apple's `git` first asks Xcode where Git
/// is: a second and two lines of noise in each session, whose temporary folder is new.
pub fn commands(path: &str) -> Vec<(&'static str, String)> {
    let mut own = vec![("nohup", "trap '' HUP\nexec \"$@\"".to_owned())];
    let git = path.split(':').map(|dir| Path::new(dir).join("git"));
    if git.into_iter().find(|git| git.is_file()) == Some(PathBuf::from("/usr/bin/git"))
        && let Ok(xcode) = std::fs::read_link("/var/db/xcode_select_link")
        && let git = xcode.join("usr/bin/git")
        && git.is_file()
    {
        let git = crate::sandbox::quote(&git.to_string_lossy());
        own.push(("git", format!("exec {git} \"$@\"")));
    }
    own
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

/// The profile of an ACP agent's own process (`acp`), whose tools are not ours: it reaches its
/// provider, reads the system and the programs of `reads`, and has `root`, its folder, and
/// `links`, its sign-in. Not the `projects`, nor another program's socket (Docker's) but
/// `socket`, where our tools are.
pub fn agent_profile(
    root: &Path,
    links: &[PathBuf],
    reads: &[PathBuf],
    projects: &[&Path],
    socket: Option<&Path>,
) -> Result<String, String> {
    let own: Vec<PathBuf> = links.iter().cloned().chain([root.to_path_buf()]).collect();
    let mut denied = denied_roots();
    let projects: Vec<PathBuf> = projects.iter().map(|project| resolve(project)).collect();
    denied.extend(projects.iter().cloned());
    let mut ancestors: Vec<PathBuf> = own
        .iter()
        .chain(reads)
        .flat_map(|path| path.ancestors().skip(1).map(Path::to_path_buf))
        .filter(|ancestor| denied.iter().any(|root| ancestor.starts_with(root)))
        .collect();
    ancestors.sort();
    ancestors.dedup();
    let mut profile = String::from("(version 1)\n(allow default)\n(deny file-write*)\n");
    profile += &format!("(deny file-read* {})\n", filter("subpath", &denied)?);
    if !ancestors.is_empty() {
        profile += &format!(
            "(allow file-read-metadata {})\n",
            filter("literal", &ancestors)?
        );
    }
    if !reads.is_empty() {
        profile += &format!("(allow file-read* {})\n", filter("subpath", reads)?);
    }
    // A program folder of the project is the project's.
    for project in projects {
        if !own.iter().any(|path| project.starts_with(path)) {
            let project = filter("subpath", &[project])?;
            profile += &format!("(deny file-read* {project})\n");
        }
    }
    profile += &format!(
        "(allow file-read* file-write* {})\n",
        filter("subpath", &own)?
    );
    profile += "(allow file-write* (literal \"/dev/null\") (literal \"/dev/zero\") \
                (literal \"/dev/tty\") (subpath \"/dev/fd\"))\n\
                (deny network-outbound (remote unix-socket))\n\
                (allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))\n";
    for path in own.iter().map(PathBuf::as_path).chain(socket) {
        profile += &format!(
            "(allow network-outbound (remote unix-socket (subpath {})))\n",
            quoted(path)?
        );
    }
    Ok(profile)
}

/// The profile of one session. Seatbelt applies the last rule that matches.
pub fn session(grants: &Grants) -> Result<Command, String> {
    let canonical = |path: &Path| {
        path.canonicalize()
            .map_err(|error| format!("{}: {error}", path.display()))
    };
    let workdir = canonical(grants.workdir)?;
    // macOS may report current_exe through the package's development link.
    // Execute the very path we grant, without also granting the link's folder.
    let exe = canonical(grants.exe)?;
    let mut read = vec![exe.clone()];
    if grants.skills.exists() {
        read.push(canonical(grants.skills)?);
    }
    for folder in [grants.outputs, grants.copies].into_iter().flatten() {
        read.push(canonical(folder)?);
    }
    for folder in grants.folders.iter().filter(|folder| folder.exists()) {
        read.push(canonical(folder)?);
    }
    // Gone since the run started: Git says so, the session still opens.
    if let Some(repository) = grants.repository.filter(|path| path.exists()) {
        read.push(canonical(repository)?);
    }
    let mut private = vec![canonical(grants.tmp)?, canonical(grants.home)?];
    if let Some(cache) = grants.cache {
        private.push(canonical(cache)?);
    }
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
    profile += &match grants.loopback.filter(|_| !grants.read_only) {
        // Its wildcard covers the relay.
        Some(taken) => loopback(taken),
        None => format!(
            "(allow network-outbound (remote ip \"localhost:{}\"))\n",
            grants.port
        ),
    };
    if !grants.read_only {
        // One rule a path: `unix-socket` heeds the first of several.
        for own in private.iter().chain([&workdir]) {
            let own = quoted(own)?;
            profile += &format!(
                "(allow network-bind (local unix-socket (subpath {own})))\n\
                 (allow network-outbound (remote unix-socket (subpath {own})))\n"
            );
        }
        for held in &secrets {
            let held = quoted(held)?;
            profile += &format!("(deny network-outbound (remote unix-socket (literal {held})))\n");
        }
    }
    profile += &format!(
        "(allow mach-lookup {})\n",
        MACH_SERVICES
            .iter()
            .map(|name| format!("(global-name \"{name}\")"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    profile += "(allow ipc-posix-shm-read* (ipc-posix-name \"apple.shm.notification_center\"))\n";
    Ok(command(&profile, &exe))
}

/// The session's own servers, on any address of this Mac, never on a port of `taken`: to
/// reach one is refused, to listen there answers `EADDRINUSE`, as it is.
/// The forms matter: allowed as `tcp4` and `tcp6` and refused as `ip`, no refusal failed in
/// 25,000 connections and 16,000 binds (macOS 26.6). Other pairs let some of the refused
/// ports through, for a reason nobody documents: each session checks its own (`leak`).
fn loopback(taken: &[u16]) -> String {
    let mut rules = String::new();
    for (action, side) in [
        ("network-bind", "local"),
        ("network-inbound", "local"),
        ("network-outbound", "remote"),
    ] {
        rules += &format!(
            "(allow {action} ({side} tcp4 \"localhost:*\") ({side} tcp6 \"localhost:*\"))\n"
        );
    }
    for port in taken {
        rules += &format!(
            "(deny network-bind (local ip \"localhost:{port}\") (with errno 48))\n\
             (deny network-outbound (remote ip \"localhost:{port}\"))\n"
        );
    }
    rules
}

/// Run inside the profile: a port of `taken` that it leaves open.
pub fn leak(taken: &[u16]) -> Option<u16> {
    taken.iter().copied().find(|&port| {
        ["127.0.0.1", "::1"].into_iter().any(|host| {
            let host: std::net::IpAddr = host.parse().expect("an address");
            let reached = TcpStream::connect_timeout(&(host, port).into(), LEAK_TIMEOUT);
            !reached.is_err_and(|error| error.kind() == ErrorKind::PermissionDenied)
                || TcpListener::bind((host, port)).is_ok()
        })
    })
}

/// The TCP ports this Mac listens on. A line that cannot be read fails them all.
pub fn listening() -> Result<Vec<u16>, String> {
    let out = Command::new("/usr/sbin/netstat")
        .args(["-an", "-p", "tcp"])
        .output()
        .map_err(|error| format!("netstat: {error}"))?;
    if !out.status.success() {
        return Err(format!("netstat: {}", out.status));
    }
    let mut ports = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.trim_end().ends_with("LISTEN"))
        .map(|line| {
            let local = line.split_whitespace().nth(3);
            local
                .and_then(|local| local.rsplit_once('.')?.1.parse().ok())
                .ok_or_else(|| format!("netstat: no port in `{line}`"))
        })
        .collect::<Result<Vec<u16>, String>>()?;
    ports.sort_unstable();
    ports.dedup();
    Ok(ports)
}

/// `sandbox-exec` with `profile`, running `program` in a new session.
fn command(profile: &str, program: &Path) -> Command {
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
        let names: Vec<_> = commands("/usr/bin").iter().map(|(name, _)| *name).collect();
        assert_eq!(names[0], "nohup");
        assert_eq!(commands("/nowhere").len(), 1);
    }

    #[test]
    fn the_ports_in_use_are_read_and_a_reachable_one_is_a_leak() {
        let taken = ["127.0.0.1:0", "[::1]:0"].map(|at| TcpListener::bind(at).unwrap());
        let ports = taken.each_ref().map(|l| l.local_addr().unwrap().port());
        let read = listening().unwrap();
        assert!(ports.iter().all(|port| read.contains(port)), "{read:?}");
        // No profile here: nothing is refused, whether a program listens there or not.
        assert_eq!(leak(&ports), Some(ports[0]));
        drop(taken);
        assert_eq!(leak(&ports), Some(ports[0]));
        assert_eq!(leak(&[]), None);
    }

    #[test]
    fn the_program_launched_is_the_one_granted_through_the_dev_link() {
        let root = std::env::temp_dir().join(format!("bash-dev-link-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let _cleanup = crate::agent::RunDir(root.clone());
        let work = root.join("work");
        std::fs::create_dir(&work).unwrap();
        let link = root.join("dev");
        std::os::unix::fs::symlink("/usr/bin", &link).unwrap();
        let exe = link.join("true");
        let grants = Grants {
            workdir: &work,
            skills: &work,
            read_only: true,
            tmp: &work,
            home: &work,
            cache: None,
            copies: None,
            folders: &[],
            outputs: None,
            exe: &exe,
            port: 1,
            loopback: None,
            guards: &[],
            repository: None,
        };
        let mut runner = session(&grants).unwrap();
        assert!(
            runner
                .env_clear()
                .current_dir(&work)
                .status()
                .unwrap()
                .success()
        );
        assert_eq!(
            runner.get_args().last(),
            Some(exe.canonicalize().unwrap().as_os_str())
        );
        std::fs::remove_file(&link).unwrap();
        assert!(session(&grants).is_err());
    }

    #[test]
    fn seatbelt_applies_a_deny_by_default_profile() {
        probe().unwrap();
    }
}
