//! The parent's side: finding the launcher, saying whether this machine can
//! sandbox at all, and how (namespaces first, else `landlock_only`), and the
//! command that runs a program through the launcher.

use super::bwrap;
use super::diagnose::{landlock_refusal, Machine};
use super::landlock_only;
use super::plan::{Plan, PROBE, PROBE_LOOPBACK};
use super::rules::{kernel_abi, MIN_ABI};
use crate::{SandboxError, SandboxProfile, Services};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

/// First argument of an executable used as its own launcher (the same flag as
/// the Windows launcher's).
pub const LAUNCH_FLAG: &str = "--orcharness-kernel-sandbox-launch";
const LAUNCHER_FILE: &str = "orcharness-kernel-sandbox-launch";
const LAUNCHER_ENV: &str = "ORCHARNESS_KERNEL_SANDBOX_LAUNCHER";

static SELF_LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// The launcher is this very executable: see [`crate::run_launcher_if_asked`].
pub(crate) fn use_self_as_launcher() {
    if let Ok(path) = std::env::current_exe() {
        let _ = SELF_LAUNCHER.set(path);
    }
}

/// Executable and leading argument of the launcher: `ORCHARNESS_KERNEL_SANDBOX_LAUNCHER`,
/// the executable itself when it can launch (the app, the CLI), then the file
/// beside it, or one level up for a test binary in `target/debug/deps`.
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

pub(super) fn launcher_command() -> Option<Command> {
    let (path, flag) = launcher()?;
    let mut command = Command::new(path);
    command.args(flag);
    Some(command)
}

/// Whether this machine confines at all. Stable results are kept for the process;
/// a transient failure is eligible for another probe. With namespaces when their probe passes (made by the
/// launcher, else through bwrap), else without ([`partial_reason`]).
pub(crate) fn status() -> Result<(), &'static str> {
    mode().map(|_| ())
}

/// Why this machine confines without namespaces (`landlock_only`): the
/// namespaces' refusal and what is lost. `None` with namespaces, or no backend.
pub(crate) fn partial_reason() -> Option<&'static str> {
    match mode() {
        Ok(Mode::Partial(reason)) => Some(reason),
        _ => None,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Landlock, seccomp and the namespaces the launcher makes.
    Namespaces,
    /// The same, the launcher run inside bwrap (`bwrap`).
    Bwrap,
    /// Landlock and seccomp alone, and why.
    Partial(&'static str),
}

type ModeResult = Result<Mode, &'static str>;

fn mode() -> ModeResult {
    static MODE: Mutex<Option<ModeResult>> = Mutex::new(None);
    probe_mode(&MODE, check)
}

fn probe_mode(
    cache: &Mutex<Option<ModeResult>>,
    check: impl FnOnce() -> Result<Result<Mode, String>, String>,
) -> ModeResult {
    let mut cached = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(result) = *cached {
        return result;
    }
    let leak = |text: String| &*Box::leak(text.into_boxed_str());
    let result = match check() {
        Ok(Ok(full)) => Ok(full),
        Ok(Err(partial)) if transient_probe_error(&partial) => {
            static TRANSIENT: OnceLock<String> = OnceLock::new();
            return Ok(Mode::Partial(TRANSIENT.get_or_init(|| {
                landlock_only::partial("namespace probe temporarily failed; it will be retried")
            })));
        }
        Ok(Err(partial)) => Ok(Mode::Partial(leak(partial))),
        Err(refusal) if transient_probe_error(&refusal) => {
            return Err("Linux: confinement probe temporarily failed; it will be retried")
        }
        Err(refusal) => Err(leak(refusal)),
    };
    *cached = Some(result);
    result
}

/// Rust's OS errors retain their errno suffix when the launcher reports them.
fn transient_probe_error(reason: &str) -> bool {
    [
        libc::EAGAIN,
        libc::EINTR,
        libc::EMFILE,
        libc::ENFILE,
        libc::ENOMEM,
    ]
    .into_iter()
    .any(|errno| reason.contains(&format!("(os error {errno})")))
}

/// Whether the launcher can give `Services::EngineLoopback` (`--probe-loopback`),
/// checked once per process after [`status`]; otherwise why not. Never without
/// namespaces (`landlock_only::LOOPBACK_REFUSED`).
pub(crate) fn loopback_status() -> Result<(), &'static str> {
    static STATUS: OnceLock<Result<(), &'static str>> = OnceLock::new();
    let through_bwrap = match mode()? {
        Mode::Partial(_) => return Err(landlock_only::LOOPBACK_REFUSED),
        mode => mode == Mode::Bwrap,
    };
    *STATUS.get_or_init(|| {
        found_launcher()
            .and_then(|launcher| match through_bwrap {
                true => Ok(bwrap::wrap(bwrap::trusted()?, &launcher)),
                false => Ok(launcher),
            })
            .and_then(|launcher| probe(launcher, PROBE_LOOPBACK))
            .map_err(|reason| &*Box::leak(reason.into_boxed_str()))
    })
}

/// Landlock ABI 4, then the namespaces' probe, made by the launcher, else through
/// bwrap; when both fail, the probe without namespaces (`landlock_only`): `Err` of
/// the partial status, or the refusal of all three.
fn check() -> Result<Result<Mode, String>, String> {
    if let Some(refusal) = landlock_refusal(&kernel_abi(), MIN_ABI, Machine::read) {
        return Err(refusal);
    }
    let Err(namespaces) = probe(found_launcher()?, PROBE) else {
        return Ok(Ok(Mode::Namespaces));
    };
    let through_bwrap =
        bwrap::trusted().and_then(|bwrap| probe(bwrap::wrap(bwrap, &found_launcher()?), PROBE));
    let Err(bwrap) = through_bwrap else {
        return Ok(Ok(Mode::Bwrap));
    };
    let bwrap = bwrap.strip_prefix("Linux: ").unwrap_or(&bwrap);
    let namespaces = format!("{namespaces}. Through bubblewrap: {bwrap}");
    match landlock_only::status() {
        Ok(()) => Ok(Err(landlock_only::partial(&namespaces))),
        Err(without) => Err(format!(
            "{namespaces}. No fallback without namespaces: {}",
            without.strip_prefix("Linux: ").unwrap_or(without)
        )),
    }
}

fn found_launcher() -> Result<Command, String> {
    launcher_command().ok_or_else(|| {
        format!("Linux: launcher {LAUNCHER_FILE} not found next to the executable ({LAUNCHER_ENV})")
    })
}

/// Runs `launcher` with `request` alone: `Err` carries the launcher's own line.
fn probe(mut launcher: Command, request: &str) -> Result<(), String> {
    let output = launcher
        .arg(request)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Linux: sandbox launcher unreachable: {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    // The launcher's own line, which says what to enable.
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = detail
        .strip_prefix("orcharness-kernel-sandbox-launch: ")
        .unwrap_or(detail);
    Err(format!("Linux: {detail}"))
}

/// Builds `program args…` wrapped in the launcher: the profile is resolved
/// here, where an error can still be shown, and applied by the launcher.
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    status().map_err(SandboxError::Unsupported)?;
    if partial_reason().is_some() {
        return landlock_only::command(program, args, profile);
    }
    // A network namespace of its own: Landlock filters TCP by port, never by host.
    if profile.services == Services::EngineLoopback {
        loopback_status().map_err(SandboxError::Unsupported)?;
    }
    // Landlock grants a hierarchy, not a family of names to come.
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "files written by name (writable_siblings) under Seatbelt only",
        ));
    }
    let mut plan = resolve(program, args, profile)?;
    plan.via_bwrap = mode() == Ok(Mode::Bwrap);
    let mut command = launcher_command().ok_or(SandboxError::Unsupported(
        "launcher orcharness-kernel-sandbox-launch not found",
    ))?;
    command.args(plan.to_args());
    Ok(command)
}

/// Nothing there: absent (`ENOENT`), or beneath a file (`ENOTDIR`), as creatable later.
fn gone(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR))
}

fn unreadable(path: &Path, error: &std::io::Error) -> SandboxError {
    let advice = if error.raw_os_error() == Some(libc::ELOOP) {
        "fix the symbolic link"
    } else {
        "make the folder traversable"
    };
    SandboxError::InvalidPath(format!(
        "protected path {} unreadable ({error}) under a writable folder of the sandbox: \
         {advice} or remove this path from the protected paths",
        path.display()
    ))
}

/// Where `path` would be once resolved, when it cannot be: its deepest folder that
/// can be, with the rest of the path as written.
fn resolved_as_far_as_possible(path: &Path) -> PathBuf {
    for folder in path.ancestors().skip(1) {
        if let Ok(resolved) = orcharness_kernel_platform::canonicalize(folder) {
            return resolved.join(path.strip_prefix(folder).unwrap_or(path));
        }
    }
    path.to_path_buf()
}

pub(super) fn resolve<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Plan, SandboxError> {
    let resolve = |path: &PathBuf| {
        orcharness_kernel_platform::canonicalize(path)
            .map_err(|_| SandboxError::Missing(path.clone()))
    };
    let all = |paths: &[PathBuf]| paths.iter().map(resolve).collect::<Result<Vec<_>, _>>();
    let writable = all(&profile.writable)?;
    let readable = all(&profile.readable)?;
    // A denied root not made yet stays, judged where it will be: nothing above it is
    // granted whole (`system_roots`), so it stays denied once made. An access error
    // on its way refuses the launch.
    // A denied link is denied where it leads and where it is named, its folder resolved:
    // a file that replaces it later (a sign-in rewriting `.codex/auth.json`) is denied
    // too, its folder granted around it (`rules::readable_around`).
    let mut denied = Vec::new();
    for path in &profile.denied {
        let resolved = crate::resolve_existing(path)?;
        if path.is_symlink() {
            if let (Some(folder), Some(name)) = (path.parent(), path.file_name()) {
                let named = crate::resolve_existing(folder)?.join(name);
                if named != resolved {
                    denied.push(named);
                }
            }
        }
        denied.push(resolved);
    }
    let beneath_writable = |path: &PathBuf| {
        writable
            .iter()
            .any(|root| path.starts_with(root) && path != root)
    };
    let within_writable = |path: &PathBuf| writable.iter().any(|root| path.starts_with(root));
    // A protected path resolved when it is `within` a writable root, `None` otherwise or
    // when it does not exist. One that cannot be resolved (a folder on its way the user
    // cannot cross) refuses the launch when it is within: dropped, its folder would be
    // granted whole. Outside every writable root it is read-only already.
    let existing = |path: &PathBuf, within: &dyn Fn(&PathBuf) -> bool| {
        match orcharness_kernel_platform::canonicalize(path) {
            Ok(path) => Ok(Some(path).filter(within)),
            Err(e) if gone(&e) => Ok(None),
            Err(e) if within(&resolved_as_far_as_possible(path)) => Err(unreadable(path, &e)),
            Err(_) => Ok(None),
        }
    };
    // A protected path absent now cannot be bound: it stays creatable (AGENTS.md), unless
    // `sandbox.linux_absent_guard` (below) gives it a placeholder.
    // Outside a writable root it is read-only already.
    let mut protected = Vec::new();
    for path in &profile.write_denied {
        protected.extend(existing(path, &beneath_writable)?);
    }
    // The worktrees whose `.git` the launcher holds, as it finds it then (`ns::protect_git`).
    // Outside a writable root it is read-only already.
    let mut git = Vec::new();
    for root in &profile.git_protected {
        git.extend(existing(root, &within_writable)?);
    }
    // Experimental `sandbox.linux_absent_guard`, off (`None`): nothing of it is computed.
    // On, each protected path absent now whose folder exists beneath a writable root, the
    // folder resolved, gets a placeholder from the launcher (`absent.rs`). Its registry is
    // passed whenever the launch binds anything there, so that the launcher can also
    // remove what a killed launch left, which the lines above saw as existing.
    let (absent, record) = match &profile.linux_absent_guard {
        None => (Vec::new(), None),
        Some(record) => {
            let mut absent = Vec::new();
            for path in &profile.write_denied {
                match std::fs::symlink_metadata(path) {
                    Err(e) if gone(&e) => {}
                    Err(e) if beneath_writable(&resolved_as_far_as_possible(path)) => {
                        // The earlier resolution already refuses a stable unreadable path.
                        // Recheck because permissions can change between the two lookups.
                        return Err(unreadable(path, &e));
                    }
                    _ => continue,
                }
                let (Some(name), Some(parent)) = (path.file_name(), path.parent()) else {
                    continue;
                };
                absent.extend(
                    existing(&parent.to_path_buf(), &within_writable)?
                        .map(|folder| folder.join(name))
                        .filter(beneath_writable),
                );
            }
            let record = (!absent.is_empty() || !protected.is_empty()).then(|| record.clone());
            (absent, record)
        }
    };
    Ok(Plan {
        writable,
        readable,
        protected,
        git,
        absent,
        record,
        denied,
        services: profile.services,
        loopback_ports: profile.loopback_ports.clone(),
        program: program.to_path_buf(),
        args: args.iter().map(|a| a.as_ref().to_owned()).collect(),
        landlock_only: false,
        via_bwrap: false,
        status_fd: None,
        sigchld_ignored: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    #[test]
    fn the_loopback_of_an_engine_is_launched_where_its_probe_passes_and_refused_otherwise() {
        let profile = SandboxProfile {
            writable: vec![],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::EngineLoopback,
            loopback_ports: vec![11434],
            local: None,
        };
        let plan = resolve(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap();
        assert_eq!(plan.loopback_ports, [11434]);
        let parsed = super::super::plan::parse(plan.to_args()).unwrap();
        assert_eq!(parsed, super::super::plan::Request::Run(plan));
        match (status(), loopback_status()) {
            (Ok(()), Ok(())) => {
                let command = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap();
                let args: Vec<_> = command.get_args().collect();
                assert!(args.windows(2).any(|w| w == ["--loopback-port", "11434"]));
                assert!(args
                    .windows(2)
                    .any(|w| w == ["--services", "engine-loopback"]));
            }
            (_, Err(reason)) => {
                let refusal = command(Path::new("/bin/true"), &[] as &[&str], &profile);
                assert!(refusal.unwrap_err().to_string().contains(reason));
            }
            (Err(_), Ok(())) => unreachable!("the loopback probe runs after the machine's"),
        }
        // A failed probe refuses with the launcher's own line, or says it said nothing.
        let mut failing = Command::new("/bin/sh");
        failing.args([
            "-c",
            "echo 'orcharness-kernel-sandbox-launch: no loopback' >&2; exit 125",
            "sh",
        ]);
        assert_eq!(
            probe(failing, PROBE_LOOPBACK),
            Err("Linux: no loopback".into())
        );
        assert_eq!(
            probe(Command::new("/bin/false"), PROBE_LOOPBACK),
            Err("Linux: ".into())
        );
    }

    /// A protected path behind a folder the user cannot cross, beneath a writable root,
    /// is neither absent nor dropped: the launch is refused, guarded or not, with what
    /// to do, so that its folder is never granted whole (without namespaces,
    /// `rules::writable_around`). Outside every writable root it is read-only already:
    /// dropped, never a refusal.
    #[test]
    fn a_protected_path_that_cannot_be_resolved_refuses_the_launch_beneath_a_writable_root() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: plain query.
        if unsafe { libc::geteuid() } == 0 {
            crate::testing::skip("root overrides the folder's permissions");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let (wt, outside) = (root.join("wt"), root.join("outside"));
        for folder in [&wt, &outside] {
            std::fs::create_dir_all(folder.join("config")).unwrap();
            std::fs::write(folder.join("config/secret"), "").unwrap();
        }
        let plain = |folder: &Path, name: &str| SandboxProfile {
            writable: vec![wt.clone()],
            writable_siblings: vec![],
            write_denied: vec![folder.join("config").join(name)],
            git_protected: vec![],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        let guarded = |folder: &Path, name: &str| SandboxProfile {
            linux_absent_guard: Some(root.join("registry")),
            ..plain(folder, name)
        };
        let profiles = [
            plain(&wt, "secret"),
            guarded(&wt, "missing"),
            plain(&outside, "secret"),
            guarded(&outside, "missing"),
        ];
        let lock = |mode| {
            for folder in [&wt, &outside] {
                let mode = std::fs::Permissions::from_mode(mode);
                std::fs::set_permissions(folder.join("config"), mode).unwrap();
            }
        };
        lock(0o0);
        let locked: Vec<_> = profiles
            .iter()
            .map(|profile| resolve(Path::new("/bin/true"), &[] as &[&str], profile))
            .collect();
        lock(0o755);
        let [inside, inside_guarded, outside_plain, outside_guarded] = locked.try_into().unwrap();
        for (refused, name) in [(inside, "secret"), (inside_guarded, "missing")] {
            let refused = refused.unwrap_err().to_string();
            let path = wt.join("config").join(name);
            assert!(refused.contains(&path.display().to_string()), "{refused}");
            assert!(refused.contains("Permission denied"), "{refused}");
            assert!(refused.contains("make the folder traversable"), "{refused}");
        }
        for dropped in [outside_plain, outside_guarded] {
            let plan = dropped.unwrap();
            assert!(plan.protected.is_empty() && plan.absent.is_empty());
        }
        // Crossable again: resolved, and an absent one is absent.
        let plan = resolve(Path::new("/bin/true"), &[] as &[&str], &profiles[0]).unwrap();
        assert_eq!(plan.protected, [wt.join("config/secret")]);
        let plan = resolve(Path::new("/bin/true"), &[] as &[&str], &profiles[1]).unwrap();
        assert_eq!(plan.absent, [wt.join("config/missing")]);
    }

    #[test]
    fn a_transient_namespace_probe_does_not_cache_partial_confinement() {
        let cache = Mutex::new(None);
        let reason = format!("fork: {}", std::io::Error::from_raw_os_error(libc::EAGAIN));
        let first = probe_mode(&cache, || Ok(Err(reason))).unwrap();
        assert!(matches!(first, Mode::Partial(_)));
        assert!(matches!(
            probe_mode(&cache, || Ok(Ok(Mode::Namespaces))),
            Ok(Mode::Namespaces)
        ));
        assert!(matches!(
            probe_mode(&cache, || panic!("a successful probe is reused")),
            Ok(Mode::Namespaces)
        ));
    }

    #[test]
    fn a_looping_protected_path_names_the_link_to_fix() {
        let path = Path::new("/synthetic/worktree/.env");
        let refused = unreadable(path, &std::io::Error::from_raw_os_error(libc::ELOOP)).to_string();
        assert!(refused.contains("/synthetic/worktree/.env"));
        assert!(refused.contains("fix the symbolic link or remove this path"));
        assert!(!refused.contains("traversable"));
    }

    #[test]
    fn the_profile_is_resolved_before_the_launch() {
        let dir = tempfile::tempdir().unwrap();
        let worktree = dir.path().join("wt");
        std::fs::create_dir_all(worktree.join(".github")).unwrap();
        std::fs::write(worktree.join("Cargo.lock"), "").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&worktree, &link).unwrap();
        let profile = SandboxProfile {
            writable: vec![link.clone()],
            writable_siblings: vec![],
            write_denied: [".github", "Cargo.lock", ".env"]
                .map(|p| link.join(p))
                .into_iter()
                // Outside the writable root: read-only already, nothing to bind.
                .chain([dir.path().join("elsewhere")])
                .collect(),
            // Named through the link: resolved.
            git_protected: vec![link.clone()],
            windows_guard: false,
            linux_absent_guard: None,
            readable: vec![],
            denied: vec![dir.path().join("absent")],
            services: Services::None,
            loopback_ports: Vec::new(),
            local: None,
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &profile).unwrap();
        let real = orcharness_kernel_platform::canonicalize(&worktree).unwrap();
        assert_eq!(plan.writable, vec![real.clone()]);
        assert_eq!(
            plan.protected,
            vec![real.join(".github"), real.join("Cargo.lock")]
        );
        assert_eq!(plan.git, vec![real.clone()]);
        // Absent, still denied where it will be.
        assert_eq!(
            plan.denied,
            vec![orcharness_kernel_platform::canonicalize(dir.path())
                .unwrap()
                .join("absent")]
        );
        // `sandbox.linux_absent_guard` off: nothing of it in the plan.
        assert!(plan.absent.is_empty() && plan.record.is_none());
        let registry = dir.path().join("registry");
        let guarded = SandboxProfile {
            linux_absent_guard: Some(registry.clone()),
            write_denied: [".env", "absent/x", "Cargo.lock"]
                .map(|p| link.join(p))
                .into_iter()
                .chain([dir.path().join("elsewhere")])
                .collect(),
            ..profile.clone()
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &guarded).unwrap();
        // Absent, its folder resolved; one whose folder is absent too stays creatable.
        assert_eq!(plan.absent, vec![real.join(".env")]);
        assert_eq!(plan.protected, vec![real.join("Cargo.lock")]);
        assert_eq!(plan.record, Some(registry.clone()));
        // Nothing beneath a writable root: no registry, nothing for the launcher to do.
        let outside = SandboxProfile {
            write_denied: vec![dir.path().join("elsewhere")],
            ..guarded
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &outside).unwrap();
        assert!(plan.absent.is_empty() && plan.record.is_none());
        let missing = SandboxProfile {
            readable: vec![dir.path().join("absent")],
            ..profile
        };
        assert!(matches!(
            resolve(Path::new("/bin/true"), &["x"], &missing),
            Err(SandboxError::Missing(_))
        ));
    }
}
