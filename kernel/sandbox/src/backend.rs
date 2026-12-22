//! Which sandbox backend this build and this machine have, and the command it wraps.

#[cfg(windows)]
use crate::appcontainer;
#[cfg(target_os = "linux")]
use crate::linux;
use crate::seatbelt::seatbelt_policy;
use crate::{SandboxError, SandboxProfile};
use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

/// Opt-in for [`CONTAINER`]: `ORCHARNESS_KERNEL_SANDBOX=container`.
pub const SANDBOX_ENV: &str = "ORCHARNESS_KERNEL_SANDBOX";
/// Backend of a Linux container made for one run (Terminal-Bench, CI): the
/// container is the boundary, so children run unwrapped and see its whole
/// file system and network. Never chosen implicitly.
pub const CONTAINER: &str = "container";
/// Whether this build has [`CONTAINER`] at all: only the Terminal-Bench binary
/// (`--features tbench`). Without it, `ORCHARNESS_KERNEL_SANDBOX=container` is ignored and
/// Linux fails closed.
pub const CONTAINER_BUILD: bool = cfg!(feature = "container");
/// Fallback of `orcharness-kernel-server` on a machine reached over SSH whose kernel cannot
/// confine (no Landlock ABI 4 or user namespaces, see `settle_server_backend`), or
/// when asked with `ORCHARNESS_KERNEL_SANDBOX=host`: children run unwrapped, with the rights of
/// the account the user logged in with, as T3 Code and Orca do. Plan mode and
/// read-only sub-agents promise what it cannot hold: refused there.
pub const HOST: &str = "host";
/// Whether this build has [`HOST`] at all: only `orcharness-kernel-server`.
pub const HOST_BUILD: bool = cfg!(feature = "host");
/// Native backend of Windows.
pub const APPCONTAINER: &str = "appcontainer";
/// Native backend of Linux: Landlock, seccomp and namespaces, when the kernel
/// has them; Landlock and seccomp alone where the namespaces are refused, a
/// partial confinement [`partial_reason`] says (see `linux`).
pub const LANDLOCK: &str = "landlock";
/// `ORCHARNESS_KERNEL_SANDBOX=none`: no backend on any platform, macOS included. Only
/// ever makes orcharness refuse; the tests use it to prove nothing starts then.
pub const NONE: &str = "none";

/// Backend selected for this process and its build, or `None` if launches are refused.
pub fn backend() -> Option<&'static str> {
    let native = if cfg!(target_os = "macos") {
        Some("seatbelt")
    } else if windows_available() {
        Some(APPCONTAINER)
    } else {
        None
    };
    choose_backend(
        native,
        std::env::var_os(SANDBOX_ENV).as_deref(),
        in_container(),
        linux_available,
    )
}

#[cfg(windows)]
fn windows_available() -> bool {
    appcontainer::available()
}

#[cfg(not(windows))]
fn windows_available() -> bool {
    false
}

/// Probes the kernel and the launcher, once per process.
#[cfg(target_os = "linux")]
fn linux_available() -> bool {
    linux::status().is_ok()
}

#[cfg(not(target_os = "linux"))]
fn linux_available() -> bool {
    false
}

/// The native backend when there is one; elsewhere the container backend only when asked for and
/// actually inside a container, so a forgotten variable on a workstation still
/// fails closed. Linux's own backend comes after the explicit choices (probed
/// only then), so that the bench in its container and `orcharness-kernel-server` keep theirs.
fn choose_backend(
    native: Option<&'static str>,
    opt_in: Option<&OsStr>,
    in_container: bool,
    linux: impl FnOnce() -> bool,
) -> Option<&'static str> {
    if opt_in == Some(OsStr::new(NONE)) {
        return None;
    }
    if native.is_some() {
        return native;
    }
    if HOST_BUILD && opt_in == Some(OsStr::new(HOST)) {
        return Some(HOST);
    }
    if CONTAINER_BUILD && opt_in == Some(OsStr::new(CONTAINER)) && in_container {
        return Some(CONTAINER);
    }
    linux().then_some(LANDLOCK)
}

/// Why `orcharness-kernel-server` runs [`HOST`], kept by `settle_server_backend`.
static HOST_REASON: OnceLock<&'static str> = OnceLock::new();
/// The reason of [`HOST`] chosen by its variable rather than for want of a sandbox.
const HOST_ASKED: &str = "ORCHARNESS_KERNEL_SANDBOX=host: no sandbox, as asked";

/// The backend of `orcharness-kernel-server`, chosen once when its daemon starts, before any
/// thread: it may set [`SANDBOX_ENV`], which every child inherits. This machine's own
/// backend when it confines (Landlock, probed as the Linux app does), so that Plan and
/// read-only sub-agents hold there too; otherwise [`HOST`], with the reason the Linux
/// app would refuse with, kept for [`host_reason`]. An explicit choice wins:
/// `ORCHARNESS_KERNEL_SANDBOX=host` forces the fallback, `none` refuses everything.
#[cfg(feature = "host")]
pub fn settle_server_backend() -> Option<&'static str> {
    let asked = std::env::var_os(SANDBOX_ENV);
    if let Some(reason) = server_fallback(asked.as_deref(), backend, unsupported_reason) {
        let _ = HOST_REASON.set(reason);
        std::env::set_var(SANDBOX_ENV, HOST);
    }
    backend()
}

/// `Some(reason)` when `orcharness-kernel-server` falls back to [`HOST`]; `None` when it keeps
/// what [`backend`] gives (`native`, probed only without an explicit choice).
#[cfg(any(feature = "host", test))]
fn server_fallback(
    asked: Option<&OsStr>,
    native: impl FnOnce() -> Option<&'static str>,
    refusal: impl FnOnce() -> &'static str,
) -> Option<&'static str> {
    if asked == Some(OsStr::new(HOST)) {
        return Some(HOST_ASKED);
    }
    if asked == Some(OsStr::new(NONE)) {
        return None;
    }
    match native() {
        Some(_) => None,
        None => Some(refusal()),
    }
}

/// Why this process runs without a sandbox ([`HOST`]): the machine's refusal (what
/// to enable for Landlock) or the explicit choice. `None` under any other backend.
pub fn host_reason() -> Option<&'static str> {
    (backend() == Some(HOST)).then(|| HOST_REASON.get().copied().unwrap_or(HOST_ASKED))
}

/// Why this process confines only partially: [`LANDLOCK`] without namespaces, with
/// the namespaces' refusal (the sysctl or step that failed) and what is lost. For
/// the status every client reads. `None` under any other backend, and with
/// namespaces.
pub fn partial_reason() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if backend() == Some(LANDLOCK) {
        return linux::partial_reason();
    }
    None
}

/// Children run without any wrapper: the boundary is outside orcharness.
pub fn unwrapped() -> bool {
    matches!(backend(), Some(CONTAINER | HOST))
}

/// Docker writes `/.dockerenv`, Podman `/run/.containerenv`.
fn in_container() -> bool {
    Path::new("/.dockerenv").exists() || Path::new("/run/.containerenv").exists()
}

/// Why [`backend`] is `None`, for the error shown before anything is created.
pub fn unsupported_reason() -> &'static str {
    if std::env::var_os(SANDBOX_ENV).is_some_and(|v| v == NONE) {
        return "ORCHARNESS_KERNEL_SANDBOX=none: sandbox refused, as asked";
    }
    #[cfg(target_os = "linux")]
    let linux = linux::status().err();
    #[cfg(not(target_os = "linux"))]
    let linux: Option<&'static str> = None;
    let asked = std::env::var_os(SANDBOX_ENV).is_some_and(|v| v == CONTAINER);
    if asked && !CONTAINER_BUILD {
        "ORCHARNESS_KERNEL_SANDBOX=container: mode reserved for the Terminal-Bench bench, absent from this binary (built without the `tbench` feature)"
    } else if asked && !in_container() {
        "ORCHARNESS_KERNEL_SANDBOX=container outside a container (neither /.dockerenv nor /run/.containerenv)"
    } else if let Some(reason) = linux {
        reason
    } else {
        "Seatbelt (macOS), AppContainer (Windows, launcher orcharness-kernel-sandbox-launch required), Landlock (Linux) or, in a dedicated container, ORCHARNESS_KERNEL_SANDBOX=container"
    }
}

/// The backend, or the refusal to show before any process (engine, kernel,
/// worktree) is started.
pub fn require() -> Result<&'static str, SandboxError> {
    backend().ok_or_else(|| SandboxError::Unsupported(unsupported_reason()))
}

/// Builds `program args…` wrapped in the sandbox. The caller sets env and stdio.
/// Under [`CONTAINER`] the profile is not applied: the container is the sandbox.
pub fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    if !unwrapped() {
        crate::check_profile(profile)?;
        if profile.local.is_some() && backend() != Some("seatbelt") {
            return Err(SandboxError::Unsupported(
                "a kernel's own servers and proxy (local) under Seatbelt only",
            ));
        }
    }
    match backend() {
        Some("seatbelt") => {}
        #[cfg(windows)]
        Some(APPCONTAINER) => return appcontainer::command(program, args, profile),
        #[cfg(target_os = "linux")]
        Some(LANDLOCK) => return linux::command(program, args, profile),
        #[cfg(feature = "container")]
        Some(CONTAINER) => {
            let mut command = Command::new(program);
            command.args(args);
            return Ok(command);
        }
        #[cfg(feature = "host")]
        Some(HOST) => {
            let mut command = Command::new(program);
            command.args(args);
            return Ok(command);
        }
        _ => return Err(SandboxError::Unsupported(unsupported_reason())),
    }
    let policy = seatbelt_policy(profile)?;
    let mut command = Command::new("/usr/bin/sandbox-exec");
    command.arg("-p").arg(policy).arg(program).args(args);
    Ok(command)
}

/// Bench build only: why a read-only kernel cannot be confined under [`CONTAINER`]
/// without namespaces. The default build has no such kernel at all.
#[cfg(not(all(feature = "container", target_os = "linux")))]
const NO_CONTAINER_READ_ONLY: &str = "read-only kernel in the bench container: reserved \
    for the bench binary on Linux (`tbench` feature), absent from this binary";

/// Whether a read-only kernel (an auxiliary session's) can be confined under
/// [`CONTAINER`], where no other child is: Landlock, seccomp and dropped
/// capabilities without namespaces (`linux::landlock_only`), probed once. `Err`
/// says why not, under any other backend and in any build without `container`
/// on Linux: such a kernel is then refused, never run unwrapped.
pub fn container_read_only() -> Result<(), &'static str> {
    if backend() != Some(CONTAINER) {
        return Err("read-only kernel of the container: outside container mode");
    }
    #[cfg(all(feature = "container", target_os = "linux"))]
    return linux::landlock_only_status();
    #[cfg(not(all(feature = "container", target_os = "linux")))]
    Err(NO_CONTAINER_READ_ONLY)
}

/// `program args…` of a read-only kernel under [`CONTAINER`], confined as
/// [`container_read_only`] says; refused when it cannot be. The caller sets env
/// and stdio, and keeps the kernel's channel on descriptors 3 and 4: every other
/// descriptor is closed before the program runs.
pub fn container_read_only_command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    container_read_only().map_err(SandboxError::Unsupported)?;
    crate::check_profile(profile)?;
    #[cfg(all(feature = "container", target_os = "linux"))]
    return linux::landlock_only_command(program, args, profile);
    #[cfg(not(all(feature = "container", target_os = "linux")))]
    {
        let _ = (program, args, profile);
        Err(SandboxError::Unsupported(NO_CONTAINER_READ_ONLY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    /// The default build cannot reach a read-only kernel of the container: it is
    /// refused, whatever the machine.
    #[test]
    fn a_read_only_kernel_of_the_container_exists_in_the_bench_build_only() {
        if cfg!(all(feature = "container", target_os = "linux")) {
            return;
        }
        let profile = SandboxProfile {
            writable: vec![],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        assert!(container_read_only().is_err());
        let refused = container_read_only_command(Path::new("/bin/true"), &[] as &[&str], &profile)
            .unwrap_err();
        assert!(matches!(refused, SandboxError::Unsupported(_)), "{refused}");
    }

    #[test]
    fn the_container_backend_needs_the_bench_build_the_opt_in_and_a_container() {
        let opt_in = Some(OsStr::new("container"));
        let (no, yes) = (|| false, || true);
        assert_eq!(
            choose_backend(Some("seatbelt"), None, false, no),
            Some("seatbelt")
        );
        // macOS keeps Seatbelt even when asked for the container backend.
        assert_eq!(
            choose_backend(Some("seatbelt"), opt_in, true, no),
            Some("seatbelt")
        );
        // The default build has no container mode: without Landlock, Linux
        // fails closed even in a container.
        let bench = if cfg!(feature = "container") {
            Some(CONTAINER)
        } else {
            None
        };
        assert_eq!(CONTAINER_BUILD, cfg!(feature = "container"));
        assert_eq!(choose_backend(None, opt_in, true, no), bench);
        assert_eq!(choose_backend(None, opt_in, false, no), None);
        assert_eq!(choose_backend(None, None, true, no), None);
        assert_eq!(
            choose_backend(None, Some(OsStr::new("off")), true, no),
            None
        );
        // `none` refuses everywhere, Seatbelt and Landlock included.
        let none = Some(OsStr::new(NONE));
        assert_eq!(choose_backend(Some("seatbelt"), none, false, yes), None);
        assert_eq!(choose_backend(None, none, true, yes), None);
    }

    #[test]
    fn landlock_comes_after_every_explicit_choice() {
        let probed = std::cell::Cell::new(false);
        let landlock = || {
            probed.set(true);
            true
        };
        // Without a variable: Landlock, found by its probe.
        assert_eq!(choose_backend(None, None, false, landlock), Some(LANDLOCK));
        assert!(probed.replace(false));
        // The bench keeps its container, and is not even probed for Landlock.
        let container = Some(OsStr::new(CONTAINER));
        let expected = if CONTAINER_BUILD { CONTAINER } else { LANDLOCK };
        assert_eq!(
            choose_backend(None, container, true, landlock),
            Some(expected)
        );
        assert_eq!(probed.replace(false), !CONTAINER_BUILD);
        // orcharness-kernel-server keeps the account's rights.
        let host = Some(OsStr::new(HOST));
        let expected = if HOST_BUILD { HOST } else { LANDLOCK };
        assert_eq!(choose_backend(None, host, false, landlock), Some(expected));
        // A kernel without Landlock: no backend.
        assert_eq!(choose_backend(None, None, false, || false), None);
    }

    #[test]
    fn orcharness_kernel_server_keeps_the_machine_sandbox_and_falls_back_to_host_only_with_a_reason(
    ) {
        let refusal = || "Linux: kernel without Landlock";
        let never = || -> Option<&'static str> { panic!("probed despite an explicit choice") };
        // Landlock there: kept, as in the Linux app.
        assert_eq!(server_fallback(None, || Some(LANDLOCK), refusal), None);
        // None there: the account's rights, with the app's own diagnosis.
        assert_eq!(
            server_fallback(None, || None, refusal),
            Some("Linux: kernel without Landlock")
        );
        // Asked for: the fallback without probing, or the refusal of `none`.
        assert_eq!(
            server_fallback(Some(OsStr::new(HOST)), never, refusal),
            Some(HOST_ASKED)
        );
        assert_eq!(
            server_fallback(Some(OsStr::new(NONE)), never, refusal),
            None
        );
        // Any other value is no choice of orcharness-kernel-server's: probed as without one.
        assert_eq!(
            server_fallback(Some(OsStr::new(CONTAINER)), || None, refusal),
            Some("Linux: kernel without Landlock")
        );
        if backend() != Some(HOST) {
            assert_eq!(host_reason(), None);
        }
    }

    /// Meaningful on Linux, inside a container, with `ORCHARNESS_KERNEL_SANDBOX=container`
    /// (the bench check runs these test binaries there); a no-op elsewhere.
    fn container_opt_in_inside_a_container() -> bool {
        !cfg!(target_os = "macos")
            && std::env::var_os(SANDBOX_ENV).is_some_and(|v| v == CONTAINER)
            && in_container()
    }

    #[test]
    fn the_default_build_refuses_to_run_without_a_sandbox_even_when_asked_for_the_container() {
        if CONTAINER_BUILD || !container_opt_in_inside_a_container() {
            return;
        }
        // Landlock when the kernel has it, never the container.
        if backend() == Some(LANDLOCK) {
            return;
        }
        assert_eq!(backend(), None);
        assert!(unsupported_reason().contains("tbench"));
        let profile = SandboxProfile {
            writable: vec![],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        assert!(matches!(
            command(Path::new("/bin/true"), &[] as &[&str], &profile),
            Err(SandboxError::Unsupported(_))
        ));
    }

    #[test]
    fn the_bench_build_uses_the_container_when_asked_inside_one() {
        if !CONTAINER_BUILD || !container_opt_in_inside_a_container() {
            return;
        }
        assert_eq!(backend(), Some(CONTAINER));
    }
}
