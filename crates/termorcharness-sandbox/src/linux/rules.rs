//! The Landlock ruleset of a child: what it reads, writes, and which TCP ports
//! it reaches. Landlock only grants: there is no rule that takes back a right
//! under a granted folder, so the system is granted root by root, around the
//! denied roots.

use super::plan::Plan;
use crate::Services;
use landlock::{
    Access, AccessFs, AccessNet, CompatLevel, Compatible, NetPort, PathBeneath, PathFd, Ruleset,
    RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope, ABI,
};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Landlock ABI 4 (Linux 6.7): files and TCP ports. Below it, no backend.
pub(crate) const MIN_ABI: i32 = 4;
/// Landlock ABI 6 (Linux 6.12): the signal and abstract Unix socket scopes,
/// required by the mode without namespaces (`landlock_only`).
#[cfg(feature = "container")]
pub(crate) const SCOPED_ABI: i32 = 6;
/// The ABI of the rights termorcharness asks for, tested on Linux 7.2 (ABI 10). What a
/// kernel between [`MIN_ABI`] and it lacks is left out (`BestEffort`): device
/// ioctls (5), the signal and abstract Unix socket scopes (6), which the PID
/// namespace and seccomp hold anyway.
const TARGET: ABI = ABI::V6;
/// TCP ports of an engine: HTTPS, and DNS over TCP for long answers.
const ENGINE_PORTS: [u16; 2] = [443, 53];
/// Character devices every program writes to.
const DEVICES: [&str; 5] = [
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
];

/// The running kernel's Landlock ABI, or why there is none (`ENOSYS`: not
/// built in; `EOPNOTSUPP`: not enabled at boot).
pub(crate) fn kernel_abi() -> std::io::Result<i32> {
    const VERSION: libc::c_uint = 1 << 0;
    // SAFETY: the version query reads no memory (null attribute, size 0).
    let abi = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            VERSION,
        )
    };
    if abi < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(abi as i32)
}

/// Restricts the calling process, then whatever it executes.
pub(crate) fn restrict(plan: &Plan) -> Result<(), String> {
    let error = |e: landlock::RulesetError| format!("Landlock : {e}");
    // Files and TCP as of ABI 4 must hold; newer rights are taken when there.
    let net = match plan.services {
        Services::None | Services::Engine => AccessNet::from_all(ABI::V4),
        // Any port out, no listening port. In a network namespace of its own
        // (EngineLoopback), out is only its own loopback, where it binds an
        // ephemeral port alone (the rule below).
        Services::Network | Services::EngineLoopback => AccessNet::BindTcp.into(),
    };
    // Without namespaces (`landlock_only`), the scopes are the only thing that keeps
    // signals and abstract sockets inside: everything of ABI 6 must hold.
    let newer = if plan.landlock_only {
        CompatLevel::HardRequirement
    } else {
        CompatLevel::BestEffort
    };
    let ruleset = Ruleset::default()
        .set_compatibility(CompatLevel::HardRequirement)
        .handle_access(AccessFs::from_all(ABI::V4))
        .and_then(|r| r.handle_access(net))
        .and_then(|r| {
            r.set_compatibility(newer)
                .handle_access(AccessFs::from_all(TARGET))
        })
        .and_then(|r| r.scope(Scope::from_all(TARGET)))
        .map_err(error)?;
    let read = AccessFs::from_read(TARGET);
    let all = AccessFs::from_all(TARGET);
    let device = AccessFs::from_file(TARGET) & !AccessFs::Execute;
    let mut grants: Vec<(PathBuf, landlock::BitFlags<AccessFs>)> = Vec::new();
    grants.extend(system_roots(&plan.denied).into_iter().map(|p| (p, read)));
    grants.extend(DEVICES.iter().map(|d| (PathBuf::from(d), device)));
    grants.extend(plan.readable.iter().map(|p| (p.clone(), read)));
    grants.extend(plan.writable.iter().map(|p| (p.clone(), all)));
    let mut created = ruleset.create().map_err(error)?;
    for (path, access) in grants {
        // A system path gone since it was listed grants nothing; the task's
        // paths were checked by the parent and exist.
        let Ok(fd) = PathFd::new(&path) else {
            continue;
        };
        // Every right must hold without namespaces: a file gets only a file's
        // rights, which the best effort of the product's mode drops by itself.
        let access = if plan.landlock_only && !path.is_dir() {
            access & AccessFs::from_file(TARGET)
        } else {
            access
        };
        created = created
            .add_rule(PathBeneath::new(fd, access))
            .map_err(error)?;
    }
    if plan.services == Services::Engine {
        // An engine's plan has no loopback port: those are the egress helper's.
        for port in ENGINE_PORTS
            .into_iter()
            .chain(plan.loopback_ports.iter().copied())
        {
            created = created
                .add_rule(NetPort::new(port, AccessNet::ConnectTcp))
                .map_err(error)?;
        }
    }
    if plan.services == Services::EngineLoopback {
        created = created
            .add_rule(NetPort::new(0, AccessNet::BindTcp))
            .map_err(error)?;
    }
    let status = created.restrict_self().map_err(error)?;
    if status.ruleset == RulesetStatus::NotEnforced {
        return Err("Landlock : règles non appliquées".into());
    }
    if plan.landlock_only
        && (status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs)
    {
        return Err(format!(
            "Landlock : règles appliquées en partie ({:?}, no_new_privs {}), refusé sans \
             espaces de noms",
            status.ruleset, status.no_new_privs
        ));
    }
    Ok(())
}

/// Every path to read of the whole system but the denied roots: the entries of
/// `/` that are not denied, and inside a folder that holds a denied root (`/`,
/// `/home`, `/run`…), its other entries, recursively. Such a folder is not
/// listable itself: a rule on it would open the denied root beneath it.
/// Links are followed, so `/var/run` leads into `/run`.
pub(crate) fn system_roots(denied: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    walk(Path::new("/"), denied, &mut found, &mut visited);
    found.into_iter().collect()
}

fn walk(
    dir: &Path,
    denied: &[PathBuf],
    found: &mut BTreeSet<PathBuf>,
    visited: &mut BTreeSet<PathBuf>,
) {
    if !visited.insert(dir.to_path_buf()) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(path) = termorcharness_platform::canonicalize(entry.path()) else {
            continue;
        };
        if denied.iter().any(|root| path.starts_with(root)) {
            continue;
        }
        if denied.iter().any(|root| root.starts_with(&path)) {
            if path.is_dir() {
                walk(&path, denied, found, visited);
            }
            continue;
        }
        found.insert(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_system_is_granted_around_the_denied_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root = termorcharness_platform::canonicalize(dir.path()).unwrap();
        let home = root.join("home");
        for path in [
            "home/u/.ssh",
            "home/v",
            "usr/bin",
            "run/user/1000",
            "run/lock",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("run"), root.join("var-run")).unwrap();
        let denied = [home.clone(), root.join("run/user")];
        let roots = system_roots(&denied);
        // Nothing of a denied root, nor any folder holding one.
        for path in &roots {
            assert!(!denied.iter().any(|d| path.starts_with(d)), "{path:?}");
            assert!(!denied.iter().any(|d| d.starts_with(path)), "{path:?}");
        }
        // The siblings of the denied roots are there, links followed.
        assert!(roots.contains(&root.join("usr")));
        assert!(roots.contains(&root.join("run/lock")));
        assert!(!roots.iter().any(|p| p.ends_with("var-run")));
        assert!(roots.contains(&PathBuf::from("/proc")) || !Path::new("/proc").exists());
    }

    #[test]
    fn the_kernel_answers_its_abi() {
        // Inside a container without Landlock the call fails: any answer is one.
        match kernel_abi() {
            Ok(abi) => assert!(abi >= 1),
            Err(e) => assert!(matches!(
                e.raw_os_error(),
                Some(libc::ENOSYS | libc::EOPNOTSUPP)
            )),
        }
    }
}
