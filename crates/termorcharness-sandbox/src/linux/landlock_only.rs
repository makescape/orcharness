//! Bench build only (feature `container`): a read-only kernel confined without
//! namespaces, for the auxiliary sessions (reviewer, compaction summary) of a
//! task in the bench container. Docker's default seccomp profile refuses
//! `unshare(CLONE_NEWUSER)` but lets Landlock through, which needs no privilege
//! once `no_new_privs` is set.
//!
//! The same plan and Landlock rules as the product's backend (`rules`), applied
//! in the caller's namespaces, with what the namespaces held taken over:
//!
//! - Files: the rules of `rules::restrict`, every right of ABI 6 required. A
//!   protected path beneath a writable root cannot be bound read-only: refused.
//!   A denied root is not hidden: its names and sizes stay visible to `stat`,
//!   never its content.
//! - Metadata Landlock leaves to a file it lets read (mode, owner, extended
//!   attributes, times): refused by seccomp (`filter::program_without_namespaces`).
//! - Processes: the Landlock scopes of ABI 6 (no signal, no abstract Unix socket
//!   outside the domain), Landlock's own ptrace rule, and seccomp against
//!   tracing, another process's memory or limits, and leaving the process group
//!   the kernel's kill reaches (`setsid`, `setpgid`).
//! - Capabilities: all dropped (bounding set when it can be, ambient, then
//!   effective, permitted and inheritable), `no_new_privs`: root in the
//!   container gets none back at `exec`.
//! - Descriptors: only the standard streams and the kernel's channel (3 and 4)
//!   survive into the program.
//!
//! No fork: the launcher confines itself and executes the program, which stays
//! the child the caller holds, in its process group.

use super::launcher::{launcher_command, resolve};
use super::plan::{Plan, PROBE_LANDLOCK_ONLY};
use super::rules::{kernel_abi, SCOPED_ABI};
use super::{filter, rules};
use crate::{SandboxError, SandboxProfile, Services};
use seccompiler::BpfProgram;
use std::ffi::OsStr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// Descriptors the program keeps: the standard streams, and the two of a
/// kernel's channel (`termorcharness-kernel` hands them down as 3 and 4).
const KEPT_FDS: libc::c_int = 5;

/// The refusal for the kernel's answer to the Landlock version query.
pub(super) fn refusal(abi: &std::io::Result<i32>) -> Option<String> {
    match abi {
        Ok(abi) if *abi >= SCOPED_ABI => None,
        Ok(abi) => Some(format!(
            "Linux : Landlock ABI {abi}, il faut l'ABI {SCOPED_ABI} (noyau 6.12 ou plus récent) \
             pour confiner un kernel en lecture seule sans espaces de noms : ses portées tiennent \
             les signaux et les sockets Unix abstraites"
        )),
        Err(error) if error.raw_os_error() == Some(libc::EOPNOTSUPP) => Some(
            "Linux : Landlock est compilé dans le noyau mais désactivé au démarrage (`lsm=`)"
                .to_owned(),
        ),
        Err(error) => Some(format!(
            "Linux : Landlock indisponible ({error}) : noyau sans Landlock, ou appel refusé par le \
             profil seccomp du conteneur"
        )),
    }
}

/// Whether this machine confines a read-only kernel without namespaces,
/// checked once per process by a real launch of the confinement; otherwise why.
pub(crate) fn status() -> Result<(), &'static str> {
    static STATUS: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *STATUS.get_or_init(|| check().map_err(|reason| &*Box::leak(reason.into_boxed_str())))
}

fn check() -> Result<(), String> {
    if let Some(refusal) = refusal(&kernel_abi()) {
        return Err(refusal);
    }
    let mut probe = launcher_command()
        .ok_or("Linux : lanceur du confinement introuvable à côté de l'exécutable")?;
    let output = probe
        .arg(PROBE_LANDLOCK_ONLY)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Linux : lanceur injoignable : {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = detail
        .strip_prefix("termorcharness-sandbox-launch : ")
        .unwrap_or(detail);
    Err(if detail.is_empty() {
        format!(
            "Linux : confinement sans espaces de noms refusé ({})",
            output.status
        )
    } else {
        format!("Linux : {detail}")
    })
}

/// Builds `program args…` wrapped in the launcher without namespaces. Only a
/// profile it can hold whole: no network of an engine, no writable sibling, no
/// protected path beneath a writable root.
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    if profile.services != Services::None || !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "sans espaces de noms, seul un kernel sans réseau ni fichier écrit par nom est confiné",
        ));
    }
    status().map_err(SandboxError::Unsupported)?;
    let mut plan = resolve(program, args, profile)?;
    // A read-only bind over itself needs a mount namespace.
    // A placeholder (`sandbox.linux_absent_guard`) too: empty when the flag is off.
    if !plan.protected.is_empty() || !plan.git.is_empty() || !plan.absent.is_empty() {
        return Err(SandboxError::Unsupported(
            "chemin protégé sous un dossier inscriptible : impossible sans espace de noms de montage",
        ));
    }
    plan.landlock_only = true;
    let mut command = launcher_command().ok_or(SandboxError::Unsupported(
        "lanceur du confinement introuvable",
    ))?;
    command.args(plan.to_args());
    Ok(command)
}

/// The launcher's probe: the whole confinement on nothing, then a check that a
/// signal to the caller is refused (the scope holds).
pub(crate) fn probe() -> Result<(), String> {
    let plan = Plan {
        writable: Vec::new(),
        readable: Vec::new(),
        protected: Vec::new(),
        git: Vec::new(),
        absent: Vec::new(),
        record: None,
        denied: Vec::new(),
        services: Services::None,
        loopback_ports: Vec::new(),
        program: PathBuf::new(),
        args: Vec::new(),
        landlock_only: true,
    };
    let filter = filter::program_without_namespaces(Services::None)?;
    confine(&plan, &filter)?;
    // SAFETY: plain syscalls; signal 0 only checks the permission.
    let refused = unsafe { libc::kill(libc::getppid(), 0) } != 0
        && std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
    if !refused {
        return Err("Landlock : la portée des signaux ne tient pas".into());
    }
    Ok(())
}

/// Confines this very process, then executes the program. Returns only on failure.
pub(crate) fn run(plan: &Plan) -> Result<i32, String> {
    if plan.services != Services::None || !plan.protected.is_empty() || !plan.git.is_empty() {
        return Err("sans espaces de noms, seul un kernel sans réseau ni chemin protégé".into());
    }
    let filter = filter::program_without_namespaces(plan.services)?;
    confine(plan, &filter)?;
    let error = Command::new(&plan.program).args(&plan.args).exec();
    eprintln!(
        "termorcharness-sandbox-launch : {} : {error}",
        plan.program.display()
    );
    Ok(match error.kind() {
        std::io::ErrorKind::NotFound => 127,
        _ => 126,
    })
}

/// Descriptors, capabilities, `no_new_privs`, Landlock, then seccomp, in that
/// order: dropping capabilities needs the syscalls seccomp refuses afterwards.
fn confine(plan: &Plan, filter: &BpfProgram) -> Result<(), String> {
    close_inherited()?;
    drop_capabilities()?;
    // SAFETY: plain syscall.
    if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, ON, NONE, NONE, NONE) } != 0 {
        return Err(format!(
            "no_new_privs : {}",
            std::io::Error::last_os_error()
        ));
    }
    rules::restrict(plan)?;
    filter::apply(filter)
}

/// Closes every descriptor above the kept ones: a writable file of the task
/// opened by the caller without close-on-exec would bypass Landlock, which
/// checks at `open`. `close_range` (Linux 5.9), else the list in /proc; an error
/// when neither can be done.
fn close_inherited() -> Result<(), String> {
    let first = KEPT_FDS as libc::c_uint;
    // SAFETY: plain syscall on descriptors no Rust value owns.
    if unsafe { libc::syscall(libc::SYS_close_range, first, libc::c_uint::MAX, 0) } == 0 {
        return Ok(());
    }
    let open: Vec<libc::c_int> = std::fs::read_dir("/proc/self/fd")
        .map_err(|e| format!("descripteurs hérités : {e}"))?
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.parse().ok())
        .collect();
    for fd in open.into_iter().filter(|fd| *fd >= KEPT_FDS) {
        // SAFETY: closing a descriptor no Rust value owns (the listing's own is closed).
        unsafe { libc::close(fd) };
    }
    Ok(())
}

#[repr(C)]
struct CapHeader {
    version: u32,
    pid: libc::c_int,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CapData {
    effective: u32,
    permitted: u32,
    inheritable: u32,
}

const CAPABILITY_VERSION_3: u32 = 0x2008_0522;
/// The kernel reads every prctl argument as an `unsigned long`: never an `int`
/// through the variadic call.
type Arg = libc::c_ulong;
const NONE: Arg = 0;
const ON: Arg = 1;

/// Every capability gone, for this process and what it executes: the ambient
/// set, then effective, permitted and inheritable. With `no_new_privs`, an
/// `exec` gives back nothing the old permitted set lacks (`commoncap.c`), root
/// included. The bounding set is emptied too when this process may (root in a
/// container holds CAP_SETPCAP by default), as a second lock.
fn drop_capabilities() -> Result<(), String> {
    let error = |what: &str| format!("{what} : {}", std::io::Error::last_os_error());
    // SAFETY: plain prctl calls with integer arguments.
    unsafe {
        if libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as Arg,
            NONE,
            NONE,
            NONE,
        ) != 0
        {
            return Err(error("capacités ambiantes"));
        }
        // PR_CAPBSET_READ fails (EINVAL) past the last capability of this kernel.
        for cap in 0..=Arg::from(u8::MAX) {
            match libc::prctl(libc::PR_CAPBSET_READ, cap, NONE, NONE, NONE) {
                held if held < 0 => break,
                1 => {
                    // Refused without CAP_SETPCAP: the permitted set below still goes.
                    libc::prctl(libc::PR_CAPBSET_DROP, cap, NONE, NONE, NONE);
                }
                _ => {}
            }
        }
    }
    let header = CapHeader {
        version: CAPABILITY_VERSION_3,
        pid: 0,
    };
    let none = [CapData {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];
    // SAFETY: a v3 header and the two data words it reads.
    if unsafe { libc::syscall(libc::SYS_capset, &header, none.as_ptr()) } != 0 {
        return Err(error("capacités"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kernel_without_scopes_is_refused_with_what_to_expect() {
        let says = |abi| refusal(&abi).unwrap_or_default();
        let old = says(Ok(5));
        assert!(old.contains("ABI 5") && old.contains("6.12"), "{old}");
        let disabled = says(Err(std::io::Error::from_raw_os_error(libc::EOPNOTSUPP)));
        assert!(disabled.contains("lsm="), "{disabled}");
        // ENOSYS, or EPERM from a container's seccomp profile: refused, never run.
        for errno in [libc::ENOSYS, libc::EPERM] {
            let missing = says(Err(std::io::Error::from_raw_os_error(errno)));
            assert!(missing.contains("indisponible"), "{missing}");
        }
        assert!(refusal(&Ok(SCOPED_ABI)).is_none());
        assert!(refusal(&Ok(10)).is_none());
    }

    #[test]
    fn only_a_profile_held_whole_is_launched() {
        let dir = tempfile::tempdir().unwrap();
        let profile = SandboxProfile {
            writable: vec![dir.path().to_path_buf()],
            writable_siblings: Vec::new(),
            write_denied: Vec::new(),
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            readable: Vec::new(),
            denied: Vec::new(),
            services: Services::Engine,
            loopback_ports: Vec::new(),
        };
        let refused = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap_err();
        assert!(refused.to_string().contains("sans réseau"), "{refused}");
        // A protected path beneath the writable root would need a read-only bind.
        let protected = dir.path().join(".env");
        std::fs::write(&protected, "").unwrap();
        let profile = SandboxProfile {
            services: Services::None,
            loopback_ports: Vec::new(),
            write_denied: vec![protected],
            git_protected: Vec::new(),
            windows_guard: false,
            linux_absent_guard: None,
            ..profile
        };
        if status().is_ok() {
            let refused = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap_err();
            assert!(refused.to_string().contains("chemin protégé"), "{refused}");
        }
    }
}
