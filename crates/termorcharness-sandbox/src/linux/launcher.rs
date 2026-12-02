//! The parent's side: finding the launcher, saying whether this machine can
//! sandbox at all, and how (namespaces first, else `landlock_only`), and the
//! command that runs a program through the launcher.

use super::diagnose::{landlock_refusal, Machine};
use super::landlock_only;
use super::plan::{Plan, PROBE, PROBE_LOOPBACK};
use super::rules::{kernel_abi, MIN_ABI};
use crate::{SandboxError, SandboxProfile, Services};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// First argument of an executable used as its own launcher (the same flag as
/// the Windows launcher's).
pub const LAUNCH_FLAG: &str = "--termorcharness-sandbox-launch";
const LAUNCHER_FILE: &str = "termorcharness-sandbox-launch";
const LAUNCHER_ENV: &str = "TERMORCHARNESS_SANDBOX_LAUNCHER";

static SELF_LAUNCHER: OnceLock<PathBuf> = OnceLock::new();

/// The launcher is this very executable: see [`crate::run_launcher_if_asked`].
pub(crate) fn use_self_as_launcher() {
    if let Ok(path) = std::env::current_exe() {
        let _ = SELF_LAUNCHER.set(path);
    }
}

/// Executable and leading argument of the launcher: `TERMORCHARNESS_SANDBOX_LAUNCHER`,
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

/// Whether this machine confines at all, checked once per process; otherwise what
/// to enable, for the refusal. With namespaces when their probe passes, else
/// without ([`partial_reason`]).
pub(crate) fn status() -> Result<(), &'static str> {
    mode().map(|_| ())
}

/// Why this machine confines without namespaces (`landlock_only`): the
/// namespaces' refusal and what is lost. `None` with namespaces, or no backend.
pub(crate) fn partial_reason() -> Option<&'static str> {
    mode().ok().flatten()
}

/// `Ok(None)`: Landlock, seccomp and namespaces. `Ok(Some(reason))`: Landlock and
/// seccomp alone. `Err`: neither.
fn mode() -> Result<Option<&'static str>, &'static str> {
    static MODE: OnceLock<Result<Option<&'static str>, &'static str>> = OnceLock::new();
    let leak = |text: String| &*Box::leak(text.into_boxed_str());
    *MODE.get_or_init(|| match check() {
        Ok(partial) => Ok(partial.map(leak)),
        Err(refusal) => Err(leak(refusal)),
    })
}

/// Whether the launcher can give `Services::EngineLoopback` (`--probe-loopback`),
/// checked once per process after [`status`]; otherwise why not. Never without
/// namespaces (`landlock_only::LOOPBACK_REFUSED`).
pub(crate) fn loopback_status() -> Result<(), &'static str> {
    static STATUS: OnceLock<Result<(), &'static str>> = OnceLock::new();
    *STATUS.get_or_init(|| {
        status()?;
        if partial_reason().is_some() {
            return Err(landlock_only::LOOPBACK_REFUSED);
        }
        found_launcher()
            .and_then(|launcher| probe(launcher, PROBE_LOOPBACK))
            .map_err(|reason| &*Box::leak(reason.into_boxed_str()))
    })
}

/// Landlock ABI 4, then the namespaces' probe; when it fails, the probe without
/// namespaces (`landlock_only`): `Some` of the partial status, or the refusal of both.
fn check() -> Result<Option<String>, String> {
    if let Some(refusal) = landlock_refusal(&kernel_abi(), MIN_ABI, Machine::read) {
        return Err(refusal);
    }
    let Err(namespaces) = probe(found_launcher()?, PROBE) else {
        return Ok(None);
    };
    match landlock_only::status() {
        Ok(()) => Ok(Some(landlock_only::partial(&namespaces))),
        Err(without) => Err(format!(
            "{namespaces}. Repli sans espaces de noms impossible : {}",
            without.strip_prefix("Linux : ").unwrap_or(without)
        )),
    }
}

fn found_launcher() -> Result<Command, String> {
    launcher_command().ok_or_else(|| {
        format!(
            "Linux : lanceur {LAUNCHER_FILE} introuvable à côté de l'exécutable ({LAUNCHER_ENV})"
        )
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
        .map_err(|e| format!("Linux : lanceur du sandbox injoignable : {e}"))?;
    if output.status.success() {
        return Ok(());
    }
    // The launcher's own line, which says what to enable.
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    let detail = detail
        .strip_prefix("termorcharness-sandbox-launch : ")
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
            "fichiers écrits par nom (writable_siblings) sous Seatbelt seulement",
        ));
    }
    let plan = resolve(program, args, profile)?;
    let mut command = launcher_command().ok_or(SandboxError::Unsupported(
        "lanceur termorcharness-sandbox-launch introuvable",
    ))?;
    command.args(plan.to_args());
    Ok(command)
}

/// Nothing there: absent (`ENOENT`), or beneath a file (`ENOTDIR`), as creatable later.
fn gone(error: &std::io::Error) -> bool {
    matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR))
}

fn unreadable(path: &Path, error: &std::io::Error) -> SandboxError {
    SandboxError::InvalidPath(format!(
        "chemin protégé {} illisible ({error}) sous un dossier inscriptible du sandbox : \
         rends le dossier traversable ou retire-le des chemins protégés",
        path.display()
    ))
}

/// Where `path` would be once resolved, when it cannot be: its deepest folder that
/// can be, with the rest of the path as written.
fn resolved_as_far_as_possible(path: &Path) -> PathBuf {
    for folder in path.ancestors().skip(1) {
        if let Ok(resolved) = termorcharness_platform::canonicalize(folder) {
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
        termorcharness_platform::canonicalize(path).map_err(|_| SandboxError::Missing(path.clone()))
    };
    let all = |paths: &[PathBuf]| paths.iter().map(resolve).collect::<Result<Vec<_>, _>>();
    let writable = all(&profile.writable)?;
    let readable = all(&profile.readable)?;
    // A name shows a granted file again beneath a denied root (`ns::hide`), its folder
    // resolved: never a grant, and never a file the profile does not grant.
    let mut named = Vec::new();
    for (name, file) in &profile.named {
        let file = resolve(file)?;
        let (Some(base), Some(folder)) = (name.file_name(), name.parent()) else {
            return Err(SandboxError::InvalidPath(name.display().to_string()));
        };
        if !readable.contains(&file) || !file.is_file() {
            return Err(SandboxError::InvalidPath(format!(
                "{} : nom d’un fichier non accordé ({})",
                name.display(),
                file.display()
            )));
        }
        named.push((resolve(&folder.to_path_buf())?.join(base), file));
    }
    // A denied root not made yet stays, judged where it will be: nothing above it is
    // granted whole (`system_roots`), so it stays denied once made. An access error
    // on its way refuses the launch.
    let denied = profile
        .denied
        .iter()
        .map(|path| crate::resolve_existing(path))
        .collect::<Result<Vec<_>, _>>()?;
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
        match termorcharness_platform::canonicalize(path) {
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
        named,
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
            named: Vec::new(),
            readable: vec![],
            denied: vec![],
            services: Services::EngineLoopback,
            loopback_ports: vec![11434],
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
            "echo 'termorcharness-sandbox-launch : boucle locale absente' >&2; exit 125",
            "sh",
        ]);
        assert_eq!(
            probe(failing, PROBE_LOOPBACK),
            Err("Linux : boucle locale absente".into())
        );
        assert_eq!(
            probe(Command::new("/bin/false"), PROBE_LOOPBACK),
            Err("Linux : ".into())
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
            crate::testing::skip("root passe outre les droits du dossier");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let root = termorcharness_platform::canonicalize(dir.path()).unwrap();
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
            named: Vec::new(),
            readable: vec![],
            denied: vec![],
            services: Services::None,
            loopback_ports: Vec::new(),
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
            assert!(
                refused.contains("rends le dossier traversable"),
                "{refused}"
            );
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
            named: Vec::new(),
            readable: vec![],
            denied: vec![dir.path().join("absent")],
            services: Services::None,
            loopback_ports: Vec::new(),
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &profile).unwrap();
        let real = termorcharness_platform::canonicalize(&worktree).unwrap();
        assert_eq!(plan.writable, vec![real.clone()]);
        assert_eq!(
            plan.protected,
            vec![real.join(".github"), real.join("Cargo.lock")]
        );
        assert_eq!(plan.git, vec![real.clone()]);
        // Absent, still denied where it will be.
        assert_eq!(
            plan.denied,
            vec![termorcharness_platform::canonicalize(dir.path())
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

    /// A name only shows a file the profile grants: it is never a grant of its own, and
    /// a name for a file not granted refuses the launch.
    #[test]
    fn a_name_shows_a_granted_file_and_grants_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = termorcharness_platform::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("real-host"), "").unwrap();
        std::fs::write(root.join("secret"), "").unwrap();
        std::os::unix::fs::symlink("real-host", root.join("host")).unwrap();
        let profile = SandboxProfile {
            readable: vec![root.join("real-host")],
            named: vec![(root.join("host"), root.join("real-host"))],
            ..crate::EngineSandbox::default().profile(Path::new("/usr"), &[])
        };
        let plan = resolve(Path::new("/bin/true"), &["x"], &profile).unwrap();
        assert!(plan.readable.contains(&root.join("real-host")));
        assert!(!plan.readable.contains(&root.join("host")));
        assert_eq!(plan.named, [(root.join("host"), root.join("real-host"))]);
        let stray = SandboxProfile {
            named: vec![(root.join("host"), root.join("secret"))],
            ..profile
        };
        assert!(resolve(Path::new("/bin/true"), &["x"], &stray).is_err());
    }
}
