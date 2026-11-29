//! The parent's side: finding the launcher, saying whether this machine can
//! sandbox at all, and the command that runs a program through the launcher.

use super::diagnose::{landlock_refusal, Machine};
use super::plan::{Plan, PROBE};
use super::rules::{kernel_abi, MIN_ABI};
use crate::{SandboxError, SandboxProfile, Services};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// First argument of an executable used as its own launcher (the same flag as
/// the Windows launcher's).
pub const LAUNCH_FLAG: &str = "--codeharness-sandbox-launch";
const LAUNCHER_FILE: &str = "codeharness-sandbox-launch";
const LAUNCHER_ENV: &str = "CODEHARNESS_SANDBOX_LAUNCHER";

static SELF_LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// The launcher is this very executable: see [`crate::run_launcher_if_asked`].
pub(crate) fn use_self_as_launcher() {
    if let Ok(path) = std::env::current_exe() {
        let _ = SELF_LAUNCHER.set(path);
    }
}

/// Executable and leading argument of the launcher: `CODEHARNESS_SANDBOX_LAUNCHER`,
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

/// Whether Landlock, seccomp and an unprivileged user namespace are all there,
/// checked once per process; otherwise what to enable, for the refusal.
pub(crate) fn status() -> Result<(), &'static str> {
    static STATUS: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *STATUS.get_or_init(|| check().map_err(|reason| &*Box::leak(reason.into_boxed_str())))
}

fn check() -> Result<(), String> {
    if let Some(refusal) = landlock_refusal(&kernel_abi(), MIN_ABI, Machine::read) {
        return Err(refusal);
    }
    let mut probe = launcher_command().ok_or_else(|| {
        format!(
            "Linux : lanceur {LAUNCHER_FILE} introuvable à côté de l'exécutable ({LAUNCHER_ENV})"
        )
    })?;
    let output = probe
        .arg(PROBE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("Linux : lanceur du sandbox injoignable : {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    // The launcher's own line, which says what to enable.
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = detail
        .strip_prefix("codeharness-sandbox-launch : ")
        .unwrap_or(detail);
    Err(format!("Linux : {detail}"))
}

/// Builds `program args…` wrapped in the launcher: the profile is resolved
/// here, where an error can still be shown, and applied by the launcher.
pub(crate) fn command<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Command, SandboxError> {
    // Landlock filters TCP by port, never by host: the loopback alone cannot be opened.
    if profile.services == Services::EngineLoopback {
        return Err(SandboxError::Unsupported(
            "réseau local d'un moteur (EngineLoopback) sous Seatbelt seulement : Landlock \
             ouvrirait ces ports vers tous les hôtes",
        ));
    }
    status().map_err(SandboxError::Unsupported)?;
    // Landlock grants a hierarchy, not a family of names to come.
    if !profile.writable_siblings.is_empty() {
        return Err(SandboxError::Unsupported(
            "fichiers écrits par nom (writable_siblings) sous Seatbelt seulement",
        ));
    }
    let plan = resolve(program, args, profile)?;
    let mut command = launcher_command().ok_or(SandboxError::Unsupported(
        "lanceur codeharness-sandbox-launch introuvable",
    ))?;
    command.args(plan.to_args());
    Ok(command)
}

pub(super) fn resolve<A: AsRef<OsStr>>(
    program: &Path,
    args: &[A],
    profile: &SandboxProfile,
) -> Result<Plan, SandboxError> {
    let resolve = |path: &PathBuf| {
        codeharness_platform::canonicalize(path).map_err(|_| SandboxError::Missing(path.clone()))
    };
    let all = |paths: &[PathBuf]| paths.iter().map(resolve).collect::<Result<Vec<_>, _>>();
    let writable = all(&profile.writable)?;
    let readable = all(&profile.readable)?;
    // A denied root that does not exist denies nothing.
    let denied = profile
        .denied
        .iter()
        .filter_map(|path| codeharness_platform::canonicalize(path).ok())
        .collect();
    let beneath_writable = |path: &PathBuf| {
        writable
            .iter()
            .any(|root| path.starts_with(root) && path != root)
    };
    // A protected path absent now cannot be bound: it stays creatable (AGENTS.md).
    // Outside a writable root it is read-only already.
    let protected = profile
        .write_denied
        .iter()
        .filter_map(|path| codeharness_platform::canonicalize(path).ok())
        .filter(beneath_writable)
        .collect();
    // The worktrees whose `.git` the launcher holds, as it finds it then (`ns::protect_git`).
    // Outside a writable root it is read-only already.
    let git = profile
        .git_protected
        .iter()
        .filter_map(|root| codeharness_platform::canonicalize(root).ok())
        .filter(|root| writable.iter().any(|w| root.starts_with(w)))
        .collect();
    Ok(Plan {
        writable,
        readable,
        protected,
        git,
        denied,
        services: profile.services,
        program: program.to_path_buf(),
        args: args.iter().map(|a| a.as_ref().to_owned()).collect(),
        landlock_only: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Services;

    #[test]
    fn the_loopback_of_an_engine_is_refused_before_any_launch() {
        let profile = SandboxProfile {
            writable: vec![],
            writable_siblings: vec![],
            write_denied: vec![],
            git_protected: vec![],
            windows_guard: false,
            readable: vec![],
            denied: vec![],
            services: Services::EngineLoopback,
        };
        let refusal = command(Path::new("/bin/true"), &[] as &[&str], &profile).unwrap_err();
        assert!(refusal.to_string().contains("EngineLoopback"), "{refusal}");
        let args =
            ["--services", "engine-loopback", "--", "/bin/true"].map(std::ffi::OsString::from);
        assert!(super::super::plan::parse(args).is_err());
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
            readable: vec![],
            denied: vec![dir.path().join("absent")],
            services: Services::None,
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &profile).unwrap();
        let real = codeharness_platform::canonicalize(&worktree).unwrap();
        assert_eq!(plan.writable, vec![real.clone()]);
        assert_eq!(
            plan.protected,
            vec![real.join(".github"), real.join("Cargo.lock")]
        );
        assert_eq!(plan.git, vec![real.clone()]);
        assert!(plan.denied.is_empty());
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
