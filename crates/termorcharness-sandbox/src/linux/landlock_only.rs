//! Confinement without namespaces: the fallback of the product's backend where
//! unprivileged user namespaces are refused (Ubuntu 23.10 and later with
//! `kernel.apparmor_restrict_unprivileged_userns=1`, a container's seccomp
//! profile), and the read-only kernel of the bench container (feature
//! `container`). Landlock needs no privilege once `no_new_privs` is set.
//!
//! The same plan and Landlock rules as with namespaces (`rules`), applied in the
//! caller's namespaces, with what the namespaces held taken over where it can be,
//! and said lost where it cannot ([`LOST`], in the status every client reads):
//!
//! - Files: the rules of `rules::restrict`, every right of ABI 6 required. A
//!   protected path beneath a writable root cannot be bound read-only: the root
//!   is granted around it (`rules::writable_around`), so its folder takes no new
//!   entry and the whole `.git` stays read-only. A denied root is not hidden:
//!   its names and sizes stay visible to `stat`, never its content.
//! - Metadata Landlock leaves to a file it lets read or a denied root it cannot
//!   hide (mode, owner, extended attributes, times): refused by seccomp
//!   (`filter::program_without_namespaces`), everywhere.
//! - Network: Landlock's TCP rules and seccomp's socket families, as with
//!   namespaces. An engine with a server of its own (`EngineLoopback`) is
//!   refused ([`LOOPBACK_REFUSED`]): without a network namespace, Landlock filters
//!   TCP by port, never by address, and cannot keep the server's ephemeral port
//!   to the engine alone.
//! - Processes: the Landlock scopes of ABI 6 (no signal, no abstract Unix socket
//!   outside the domain), Landlock's own ptrace rule, and seccomp against
//!   tracing, another process's memory or limits. No PID namespace: the launcher
//!   is a child subreaper and kills every descendant left when the program ends,
//!   `setsid` included; the kernel cannot leave the process group its caller
//!   kills. A descendant of an engine that left the group survives a launcher
//!   killed before its program ended.
//! - Capabilities: all dropped (bounding set when it can be, ambient, then
//!   effective, permitted and inheritable), `no_new_privs`: root in a
//!   container gets none back at `exec`.
//! - Descriptors: only the standard streams and the kernel's channel (3 and 4)
//!   survive into the program.

use super::launcher::{launcher_command, resolve};
use super::plan::{Plan, PROBE_LANDLOCK_ONLY};
use super::rules::{kernel_abi, SCOPED_ABI};
use super::run::{
    end_like, forward_signals, open_fds, quiet, reset_sigchld, restore_sigchld, SETUP_FAILED,
};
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

/// What the fallback loses against the namespaces, as the status says it.
pub(crate) const LOST: &str = "Perdu par rapport au confinement complet : \
    1) les racines refusées (dossiers personnels, /tmp, /run/user) ne sont pas cachées, \
    seulement illisibles : leurs noms et tailles restent visibles par `stat` ; \
    2) les autres processus de la machine restent visibles (`ps`, /proc/<pid>/cmdline) ; \
    3) un chemin protégé sous un dossier inscriptible (.env, .git) n'est tenu qu'en retirant \
    l'écriture directe dans son dossier : à la racine du worktree et dans chaque dossier menant \
    à un chemin protégé, rien ne se crée, ne se supprime ni ne se renomme, et tout le .git est \
    en lecture seule (git add et git commit échouent dans le kernel) ; \
    4) chmod, chown, utime et attributs étendus refusés partout, dossier de travail compris ; \
    5) un moteur avec serveur local (boucle locale, OpenCode) refusé sous le sandbox du moteur ; \
    6) sans espace de noms PID, un descendant d'un moteur sorti de son groupe (`setsid`) survit \
    au lanceur tué avant la fin de son programme";

/// Why `Services::EngineLoopback` is refused without namespaces.
pub(crate) const LOOPBACK_REFUSED: &str = "Linux : confinement partiel, sans espace de noms \
    réseau : Landlock filtre le TCP par port et non par adresse, il ne peut pas réserver le port \
    éphémère du serveur local d'un moteur à ce moteur sans l'ouvrir à toute la machine ; boucle \
    locale refusée";

/// The status of the fallback: partial, why (the namespaces' own refusal, which
/// names the sysctl or the step that failed), and what is lost.
pub(crate) fn partial(cause: &str) -> String {
    let cause = cause.strip_prefix("Linux : ").unwrap_or(cause);
    format!(
        "Linux : confinement partiel (Landlock et seccomp, sans espaces de noms). Cause : \
         {cause}. {LOST}"
    )
}

/// The refusal for the kernel's answer to the Landlock version query.
pub(super) fn refusal(abi: &std::io::Result<i32>) -> Option<String> {
    match abi {
        Ok(abi) if *abi >= SCOPED_ABI => None,
        Ok(abi) => Some(format!(
            "Linux : Landlock ABI {abi}, il faut l'ABI {SCOPED_ABI} (noyau 6.12 ou plus récent) \
             pour confiner sans espaces de noms : ses portées tiennent les signaux et les sockets \
             Unix abstraites"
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

/// Whether this machine confines without namespaces, checked once per process by
/// a real launch of the confinement; otherwise why.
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

/// Builds `program args…` wrapped in the launcher without namespaces. Refused:
/// files written by name (Seatbelt only, as with namespaces) and the loopback of
/// an engine ([`LOOPBACK_REFUSED`]).
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    if profile.services == Services::EngineLoopback {
        return Err(SandboxError::Unsupported(LOOPBACK_REFUSED));
    }
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "fichiers écrits par nom (writable_siblings) sous Seatbelt seulement",
        ));
    }
    status().map_err(SandboxError::Unsupported)?;
    let mut plan = resolve(program, args, profile)?;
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

/// Runs the program confined, in the launcher's process group, and ends like it.
/// The launcher stays unconfined as the program's parent: a child subreaper that
/// passes its signals on and, once the program ends, kills every descendant left
/// (orphans come back to it, `setsid` or not). What no PID namespace backs: a
/// launcher killed by SIGKILL leaves those to its caller's `killpg`, which a
/// descendant out of the group escapes (refused to the kernel by seccomp).
pub(crate) fn run(plan: &Plan) -> Result<i32, String> {
    if plan.services == Services::EngineLoopback {
        return Err(LOOPBACK_REFUSED.into());
    }
    let filter = filter::program_without_namespaces(plan.services)?;
    close_inherited()?;
    reset_sigchld();
    // SAFETY: plain syscalls; the launcher has a single thread.
    let launcher = unsafe {
        if libc::prctl(libc::PR_SET_CHILD_SUBREAPER, ON, NONE, NONE, NONE) != 0 {
            return Err(format!(
                "récupération des descendants : {}",
                std::io::Error::last_os_error()
            ));
        }
        libc::getpid()
    };
    // SAFETY: no other thread exists in the launcher.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork : {}", std::io::Error::last_os_error())),
        0 => std::process::exit(start(plan, &filter, launcher)),
        program => {
            // Only the program holds the caller's pipes and the kernel's channel.
            quiet(&open_fds(), &[]);
            forward_signals(program);
            let ended = wait_program(program);
            end_descendants();
            ended.map(end_like)
        }
    }
}

/// The program's side of [`run`]: confined, then executed. Returns only on failure.
fn start(plan: &Plan, filter: &BpfProgram, launcher: libc::pid_t) -> i32 {
    // SAFETY: plain syscalls.
    unsafe {
        libc::prctl(
            libc::PR_SET_PDEATHSIG,
            libc::SIGKILL as Arg,
            NONE,
            NONE,
            NONE,
        )
    };
    // The launcher may have died before PDEATHSIG was set.
    if unsafe { libc::getppid() } != launcher {
        return SETUP_FAILED;
    }
    if let Err(reason) = confine(plan, filter) {
        eprintln!("termorcharness-sandbox-launch : {reason}");
        return SETUP_FAILED;
    }
    restore_sigchld();
    let error = Command::new(&plan.program).args(&plan.args).exec();
    eprintln!(
        "termorcharness-sandbox-launch : {} : {error}",
        plan.program.display()
    );
    match error.kind() {
        std::io::ErrorKind::NotFound => 127,
        _ => 126,
    }
}

/// The wait status of the program, reaping the orphans that come back meanwhile.
fn wait_program(program: libc::pid_t) -> Result<libc::c_int, String> {
    loop {
        let mut raw = 0;
        // SAFETY: plain syscall.
        let pid = unsafe { libc::waitpid(-1, &mut raw, 0) };
        if pid == program {
            return Ok(raw);
        }
        let error = std::io::Error::last_os_error();
        if pid < 0 && error.kind() != std::io::ErrorKind::Interrupted {
            return Err(format!("attente du programme : {error}"));
        }
    }
}

/// Kills and reaps every child of the launcher until none is left: what the
/// program left behind comes back to the subreaper as its parents die.
fn end_descendants() {
    loop {
        let children = children();
        for pid in &children {
            // SAFETY: plain syscall on our own child, not reaped yet.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        // Blocks only on children just killed: one that cannot be listed is left.
        let flags = if children.is_empty() {
            libc::WNOHANG
        } else {
            0
        };
        // SAFETY: plain syscall.
        let reaped = unsafe { libc::waitpid(-1, std::ptr::null_mut(), flags) };
        let interrupted = std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted;
        if reaped == 0 || (reaped < 0 && !interrupted) {
            return;
        }
    }
}

/// The launcher's children, from each of its threads' `children` file.
fn children() -> Vec<libc::pid_t> {
    let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
        return Vec::new();
    };
    tasks
        .flatten()
        .filter_map(|task| std::fs::read_to_string(task.path().join("children")).ok())
        .flat_map(|text| {
            text.split_whitespace()
                .filter_map(|pid| pid.parse().ok())
                .collect::<Vec<_>>()
        })
        .collect()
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
    fn the_loopback_of_an_engine_and_files_by_name_are_refused() {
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
            services: Services::EngineLoopback,
            loopback_ports: Vec::new(),
        };
        let refused = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap_err();
        assert!(refused.to_string().contains("boucle locale"), "{refused}");
        let by_name = SandboxProfile {
            services: Services::Engine,
            writable_siblings: vec![dir.path().join("x.json")],
            ..profile
        };
        let refused = command(Path::new("/bin/true"), &[] as &[&str], &by_name).unwrap_err();
        assert!(
            refused.to_string().contains("writable_siblings"),
            "{refused}"
        );
    }

    #[test]
    fn the_partial_status_says_its_cause_and_what_is_lost() {
        let said = partial("Linux : /proc/self/uid_map : Operation not permitted (os error 1)");
        assert!(said.starts_with("Linux : confinement partiel"), "{said}");
        assert!(said.contains("Cause : /proc/self/uid_map"), "{said}");
        for lost in ["stat", ".git", "chmod", "boucle locale", "setsid"] {
            assert!(said.contains(lost), "{lost}: {said}");
        }
    }
}
