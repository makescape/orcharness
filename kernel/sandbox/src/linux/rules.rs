//! The Landlock ruleset of a child: what it reads, writes, and which TCP ports
//! it reaches. Landlock only grants: there is no rule that takes back a right
//! under a granted folder, so the system is granted root by root, around the
//! denied roots.

use super::plan::Plan;
use crate::Services;
use landlock::{
    Access, AccessFs, AccessNet, CompatLevel, Compatible, NetPort, PathBeneath, PathFd, Ruleset,
    RulesetAttr, RulesetCreated, RulesetCreatedAttr, RulesetStatus, Scope, ABI,
};
use std::collections::{BTreeSet, HashSet};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Path, PathBuf};

/// Landlock ABI 4 (Linux 6.7): files and TCP ports. Below it, no backend.
pub(crate) const MIN_ABI: i32 = 4;
/// Landlock ABI 6 (Linux 6.12): the signal and abstract Unix socket scopes,
/// required by the mode without namespaces (`landlock_only`).
pub(crate) const SCOPED_ABI: i32 = 6;
/// The ABI of the rights orcharness asks for, tested on Linux 7.2 (ABI 10). What a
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
    let error = |e: landlock::RulesetError| format!("Landlock: {e}");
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
    for root in &plan.readable {
        let (on_the_way, around) = readable_around(root, &plan.denied);
        grants.extend(
            on_the_way
                .into_iter()
                .map(|p| (p, AccessFs::ReadDir.into())),
        );
        grants.extend(around.into_iter().map(|p| (p, read)));
    }
    if !plan.landlock_only {
        grants.extend(plan.writable.iter().map(|p| (p.clone(), all)));
    }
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
    // Without a mount namespace, nothing binds a protected path read-only: the
    // writable roots are granted around them instead, on the descriptors found.
    if plan.landlock_only {
        let rule = |created: &mut RulesetCreated, found: Found, access| {
            let access = if found.dir {
                access
            } else {
                access & AccessFs::from_file(TARGET)
            };
            let refused =
                |e: &dyn std::fmt::Display| format!("Landlock: {}: {e}", found.path.display());
            let fd = found.fd.try_clone().map_err(|e| refused(&e))?;
            created
                .add_rule(PathBeneath::new(fd, access))
                .map(drop)
                .map_err(|e| refused(&e))
        };
        let shared = std::cell::RefCell::new(&mut created);
        writable_around(
            &plan.writable,
            &held(plan),
            &mut |found| rule(&mut shared.borrow_mut(), found, read),
            &mut |found| rule(&mut shared.borrow_mut(), found, all),
        )?;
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
        return Err("Landlock: rules not enforced".into());
    }
    if plan.landlock_only
        && (status.ruleset != RulesetStatus::FullyEnforced || !status.no_new_privs)
    {
        return Err(format!(
            "Landlock: rules partly enforced ({:?}, no_new_privs {}), refused without \
             namespaces",
            status.ruleset, status.no_new_privs
        ));
    }
    Ok(())
}

/// What the mode without namespaces holds read-only beneath a writable root: the
/// protected paths that exist, the `.git` entry of each protected worktree whatever
/// it is (folder, file or link), and, under `sandbox.linux_absent_guard`, the
/// protected paths absent now, so that their folder refuses to create them.
pub(crate) fn held(plan: &Plan) -> Vec<PathBuf> {
    plan.protected
        .iter()
        .cloned()
        .chain(plan.git.iter().map(|root| root.join(crate::GIT_ENTRY)))
        .chain(plan.absent.iter().cloned())
        .collect()
}

/// A file as the kernel knows it, whatever its name: device and inode.
type Inode = (libc::dev_t, libc::ino_t);

/// What [`writable_around`] found for one path: its descriptor, opened once without
/// following a link, and whether it is a folder.
pub(crate) struct Found<'a> {
    pub path: &'a Path,
    pub fd: &'a OwnedFd,
    pub dir: bool,
}

/// The writable roots granted around `held` without a mount namespace: Landlock only
/// grants, and a right on a folder covers everything beneath it. A root holding no
/// held path is writable whole. Otherwise it, and each folder on the way to a held
/// path, is only readable (`read`): nothing is created, removed or renamed directly
/// in it. Each other entry of such a folder is writable whole (`write`), as listed at
/// the launch; a link is never granted (its target keeps its own rules).
///
/// By descriptor from the root down, never by name again: each entry is opened once
/// with `O_PATH | O_NOFOLLOW`, its kind read on that descriptor, a folder listed
/// through it (`/proc/self/fd/N`), and the rule made on it, so that a rename swapping
/// a folder for a link meanwhile grants the link itself, nothing it leads to. A held
/// path, and each folder on the way to it, is recognized by its name, compared
/// without case (a case-insensitive folder, `chattr +F`), and by the inode it had
/// when [`Marks::read`] looked: an atomic save that gives `.env` a new inode keeps its
/// name, a hard link keeps its inode. A held path or a folder on the way to one that
/// exists but cannot be opened fails the launch here too; the parent refused it
/// already when it could not resolve it (`launcher::resolve`).
pub(crate) fn writable_around(
    writable: &[PathBuf],
    held: &[PathBuf],
    read: &mut dyn FnMut(Found) -> Result<(), String>,
    write: &mut dyn FnMut(Found) -> Result<(), String>,
) -> Result<(), String> {
    Marks::read(writable, held)?.walk(writable, read, write)
}

/// What [`writable_around`] holds, by name and by inode.
struct Marks {
    held_names: Vec<PathBuf>,
    held: HashSet<Inode>,
    on_the_way: HashSet<Inode>,
}

/// A path as compared with a held one: lower case, so that a case-insensitive folder
/// cannot give a held name another spelling. It only ever holds more.
fn folded(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

impl Marks {
    fn read(writable: &[PathBuf], held: &[PathBuf]) -> Result<Self, String> {
        let inode = |path: &Path| -> Result<Option<Inode>, String> {
            match super::ns::open_at(None, path, 0).and_then(|fd| super::ns::stat(&fd)) {
                Ok(stat) => Ok(Some((stat.st_dev, stat.st_ino))),
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(None),
                Err(e) => Err(format!("protected path {}: {e}", path.display())),
            }
        };
        let mut marks = Marks {
            held_names: held.iter().map(|path| folded(path)).collect(),
            held: HashSet::new(),
            on_the_way: HashSet::new(),
        };
        for path in held {
            marks.held.extend(inode(path)?);
            for folder in path.ancestors().skip(1) {
                if !writable.iter().any(|root| folder.starts_with(root)) {
                    break;
                }
                marks.on_the_way.extend(inode(folder)?);
            }
        }
        Ok(marks)
    }

    fn walk(
        &self,
        writable: &[PathBuf],
        read: &mut dyn FnMut(Found) -> Result<(), String>,
        write: &mut dyn FnMut(Found) -> Result<(), String>,
    ) -> Result<(), String> {
        for root in writable {
            let fd = super::ns::open_at(None, root, 0)
                .map_err(|e| format!("{}: {e}", root.display()))?;
            around(root, fd, self, &mut HashSet::new(), read, write)?;
        }
        Ok(())
    }

    fn holds(&self, path: &Path, inode: Inode) -> bool {
        let name = folded(path);
        self.held.contains(&inode) || self.held_names.contains(&name)
    }

    fn leads_to_one(&self, path: &Path, inode: Inode) -> bool {
        let name = folded(path);
        self.on_the_way.contains(&inode) || self.held_names.iter().any(|h| h.starts_with(&name))
    }
}

fn around(
    path: &Path,
    fd: OwnedFd,
    marks: &Marks,
    ancestors: &mut HashSet<Inode>,
    read: &mut dyn FnMut(Found) -> Result<(), String>,
    write: &mut dyn FnMut(Found) -> Result<(), String>,
) -> Result<(), String> {
    // Not granted when it cannot be read: closed, never open.
    let Ok(stat) = super::ns::stat(&fd) else {
        return Ok(());
    };
    let kind = stat.st_mode & libc::S_IFMT;
    let inode = (stat.st_dev, stat.st_ino);
    if kind == libc::S_IFLNK || marks.holds(path, inode) {
        return Ok(());
    }
    let dir = kind == libc::S_IFDIR;
    if dir && ancestors.contains(&inode) {
        return Err(format!("mount loop under writable path {}", path.display()));
    }
    if !marks.leads_to_one(path, inode) {
        return write(Found { path, fd: &fd, dir });
    }
    // On the way to a held path but no folder any more: nothing to list, nothing granted.
    if !dir {
        return Ok(());
    }
    read(Found { path, fd: &fd, dir })?;
    // The folder this descriptor names, wherever its name has gone since.
    let Ok(entries) = std::fs::read_dir(format!("/proc/self/fd/{}", fd.as_raw_fd())) else {
        return Ok(());
    };
    ancestors.insert(inode);
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Ok(child) = super::ns::open_at(Some(&fd), Path::new(&name), 0) {
            around(&path.join(&name), child, marks, ancestors, read, write)?;
        }
    }
    ancestors.remove(&inode);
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
    walk(
        Path::new("/"),
        Path::new("/"),
        denied,
        &mut found,
        &mut visited,
    );
    found.into_iter().collect()
}

/// What a readable root grants: itself whole, or, when it holds denied paths (the
/// user's home and the secret stores in it), the same walk as [`system_roots`] from it.
/// Each of its folders on the way to a denied path is then only listable (the first
/// list), its other entries readable whole (the second). Landlock's `ReadDir` covers
/// what lies beneath too: the names in a denied folder can be listed, never read; with
/// namespaces it is an empty tmpfs anyway (`ns::hide`). A folder reached through a link
/// out of the root is walked but never made listable.
pub(crate) fn readable_around(root: &Path, denied: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    if !denied.iter().any(|d| d.starts_with(root) && d != root) {
        return (Vec::new(), vec![root.to_path_buf()]);
    }
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    walk(root, root, denied, &mut found, &mut visited);
    let on_the_way = visited
        .into_iter()
        .filter(|p| p.starts_with(root))
        .collect();
    (on_the_way, found.into_iter().collect())
}

/// The walk from `origin`, granted already beneath the denied roots that hold it (a
/// home under `/home`): those deny only what lies out of it, reached through a link.
fn walk(
    origin: &Path,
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
        let Ok(path) = orcharness_kernel_platform::canonicalize(entry.path()) else {
            continue;
        };
        if denied.iter().any(|root| {
            path.starts_with(root) && !(origin.starts_with(root) && path.starts_with(origin))
        }) {
            continue;
        }
        if denied.iter().any(|root| root.starts_with(&path)) {
            if path.is_dir() {
                walk(origin, &path, denied, found, visited);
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
    fn reentering_an_ancestor_inode_refuses_a_mount_loop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let fd = super::super::ns::open_at(None, root, 0).unwrap();
        let stat = super::super::ns::stat(&fd).unwrap();
        let mut ancestors = HashSet::from([(stat.st_dev, stat.st_ino)]);
        let marks = Marks::read(&[root.to_path_buf()], &[]).unwrap();
        let refuse = around(
            root,
            fd,
            &marks,
            &mut ancestors,
            &mut |_| panic!("a loop must not be granted"),
            &mut |_| panic!("a loop must not be granted"),
        )
        .unwrap_err();
        assert!(refuse.contains("mount loop under writable path"));
    }

    #[test]
    fn the_system_is_granted_around_the_denied_roots() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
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

    /// A home under a denied `/home` is granted around its secret store; a link out of it
    /// reaches what the system grants, never another home.
    #[test]
    fn a_readable_home_is_granted_around_what_it_holds_denied() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let home = root.join("home/u");
        for path in [
            "home/u/.ssh",
            "home/u/lab",
            "home/u/.config/gh",
            "home/v",
            "usr",
        ] {
            std::fs::create_dir_all(root.join(path)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("home/v"), home.join("peek")).unwrap();
        std::os::unix::fs::symlink(root.join("usr"), home.join("tools")).unwrap();
        let denied = [
            root.join("home"),
            home.join(".ssh"),
            home.join(".config/gh"),
        ];
        let (on_the_way, around) = readable_around(&home, &denied);
        assert_eq!(on_the_way, [home.clone(), home.join(".config")]);
        assert_eq!(around, [home.join("lab"), root.join("usr")]);
        // Nothing denied in it: whole.
        assert_eq!(
            readable_around(&home.join("lab"), &denied),
            (vec![], vec![home.join("lab")])
        );
    }

    /// The paths [`writable_around`] grants read only, then whole, sorted, with
    /// `between` run after the held paths are read and before the walk.
    fn granted_after(
        writable: &[PathBuf],
        held: &[PathBuf],
        between: impl FnOnce(),
    ) -> (Vec<PathBuf>, Vec<PathBuf>) {
        let (mut read, mut write) = (Vec::new(), Vec::new());
        let marks = Marks::read(writable, held).unwrap();
        between();
        marks
            .walk(
                writable,
                &mut |found| {
                    read.push(found.path.to_path_buf());
                    Ok(())
                },
                &mut |found| {
                    write.push(found.path.to_path_buf());
                    Ok(())
                },
            )
            .unwrap();
        read.sort();
        write.sort();
        (read, write)
    }

    fn granted(writable: &[PathBuf], held: &[PathBuf]) -> (Vec<PathBuf>, Vec<PathBuf>) {
        granted_after(writable, held, || {})
    }

    /// An atomic save of a held file (a new inode under its name) between the reading
    /// of the held paths and the walk: still held, by its name.
    #[test]
    fn a_held_file_replaced_by_rename_before_the_walk_stays_held() {
        let dir = tempfile::tempdir().unwrap();
        let wt = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        std::fs::write(wt.join(".env"), "old").unwrap();
        std::fs::write(wt.join("README.md"), "").unwrap();
        let (read, write) = granted_after(std::slice::from_ref(&wt), &[wt.join(".env")], || {
            std::fs::write(wt.join(".env.tmp"), "new").unwrap();
            std::fs::rename(wt.join(".env.tmp"), wt.join(".env")).unwrap();
        });
        assert_eq!(read, std::slice::from_ref(&wt));
        assert_eq!(write, [wt.join("README.md")]);
    }

    /// A held path that exists but cannot be looked at fails the launch, never grants
    /// the folder it is in.
    #[test]
    fn a_held_path_that_cannot_be_read_fails_closed() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: plain query.
        if unsafe { libc::geteuid() } == 0 {
            crate::testing::skip("root overrides the folder's permissions");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let wt = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(wt.join("config")).unwrap();
        std::fs::write(wt.join("config/secret"), "").unwrap();
        std::fs::set_permissions(wt.join("config"), std::fs::Permissions::from_mode(0o0)).unwrap();
        let refused = Marks::read(std::slice::from_ref(&wt), &[wt.join("config/secret")]);
        std::fs::set_permissions(wt.join("config"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(refused.is_err());
    }

    #[test]
    fn without_namespaces_a_writable_root_is_granted_around_what_it_holds() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        let wt = root.join("wt");
        for folder in ["wt/.git/hooks", "wt/src", "wt/.github/workflows", "other"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in ["wt/.env", "wt/README.md", "wt/.github/CODEOWNERS"] {
            std::fs::write(root.join(file), "").unwrap();
        }
        std::os::unix::fs::symlink(root.join("other"), wt.join("link")).unwrap();
        // Another spelling of the held name, as a case-insensitive folder answers it,
        // and a second name of the held file (a hard link).
        std::fs::hard_link(wt.join(".env"), wt.join(".Env")).unwrap();
        std::fs::hard_link(wt.join(".env"), wt.join("copy")).unwrap();
        let held = [
            wt.join(".env"),
            wt.join(".git"),
            wt.join(".github/workflows"),
        ];
        let (read, write) = granted(&[wt.clone(), root.join("other")], &held);
        // The root and the folder on the way to a held path: read only.
        assert_eq!(read, [wt.clone(), wt.join(".github")]);
        // Every other entry writable whole; the link and the held file, under either
        // name, granted nothing.
        assert_eq!(
            write,
            [
                root.join("other"),
                wt.join(".github/CODEOWNERS"),
                wt.join("README.md"),
                wt.join("src"),
            ]
        );
        // Nothing held: the root whole, unread.
        assert_eq!(granted(std::slice::from_ref(&wt), &[]), (vec![], vec![wt]));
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
