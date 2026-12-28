//! The user's home as a sandboxed kernel reads it (Linux, issue #179): readable but for
//! the hidden paths in it, and only while no hidden file has another name.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

/// A session-local grant bound to the identity of an existing directory.
/// The request names only a path. Identity comes from the trusted host.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DirectoryGrant {
    path: PathBuf,
    device: u64,
    inode: u64,
    /// Read-only to every process of the task: only the host writes there, one approved
    /// file at a time. Absent from the journal otherwise, so that a version which does not
    /// know it refuses the session instead of opening the folder for writing.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    asked: bool,
}

impl DirectoryGrant {
    /// The same folder, readable but written by the host alone.
    #[must_use]
    pub fn asked(mut self) -> Self {
        self.asked = true;
        self
    }

    /// Whether a write there takes a decision of its own ([`Self::asked`]).
    pub fn is_asked(&self) -> bool {
        self.asked
    }

    /// The device and inode seen at admission.
    pub fn identity(&self) -> (u64, u64) {
        (self.device, self.inode)
    }

    /// Capture the directory itself, resolving aliases once at admission.
    pub fn capture(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("extraDirectories requires absolute paths"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let path = orcharness_kernel_platform::canonicalize(path)?;
            let meta = path.symlink_metadata()?;
            if !meta.is_dir()
                || path
                    .to_str()
                    .is_none_or(|s| s.chars().any(char::is_control))
            {
                return Err(io::Error::other("invalid extra directory"));
            }
            Ok(Self {
                path,
                device: meta.dev(),
                inode: meta.ino(),
                asked: false,
            })
        }
        #[cfg(not(unix))]
        Err(io::Error::other(
            "extra directories are unavailable on this platform",
        ))
    }

    /// Canonical path recorded when this grant was created.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reject removed or replaced directories, including symlink substitutions.
    pub fn verify(&self) -> io::Result<()> {
        let now = Self::capture(&self.path)?;
        if (now.path, now.device, now.inode) != (self.path.clone(), self.device, self.inode) {
            return Err(io::Error::other("extra directory changed since admission"));
        }
        Ok(())
    }
}

type FileIdentity = (u64, u64);

/// The home a sandboxed kernel reads, and the hidden paths whose files are checked at
/// each launch ([`HomeAccess::check`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeAccess {
    /// Resolved home directory considered for a read-only sandbox grant.
    pub path: PathBuf,
    /// The hidden paths whose content must have no other name: the secret stores, and
    /// the folders of orcharness's data that hold logins and secrets. Also denied by
    /// the caller (`KernelConfig::denied_roots`).
    pub hidden: Vec<PathBuf>,
}

impl HomeAccess {
    /// What else to deny for the home to be read: the targets of the links found in
    /// the hidden paths (a key linked from a dotfiles folder), walked in turn. `None`
    /// when the home must stay hidden for this launch: a hidden regular file has
    /// another name (a hard link, which the walk around the hidden paths cannot see
    /// and would grant), or a hidden path cannot be walked, so nothing can be told.
    pub fn check(&self) -> Option<Vec<PathBuf>> {
        self.check_for_launch(std::iter::empty()).ok().flatten()
    }

    /// Also validate the explicit grants, which remain readable when the home is hidden.
    pub(crate) fn check_for_launch<'a>(
        &self,
        roots: impl IntoIterator<Item = &'a Path>,
    ) -> io::Result<Option<Vec<PathBuf>>> {
        let mut targets = BTreeSet::new();
        let mut walked = BTreeSet::new();
        let mut aliases = BTreeSet::new();
        let mut complete = true;
        for path in &self.hidden {
            complete &= walk(path, &mut targets, &mut walked, &mut aliases).is_some();
        }
        if !aliases.is_empty() && explicit_grant_contains_alias(roots, &aliases)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "a kernel grant contains another link to a protected file",
            ));
        }
        Ok((complete && aliases.is_empty()).then(|| targets.into_iter().collect()))
    }
}

#[cfg(unix)]
fn walk(
    path: &Path,
    targets: &mut BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
    aliases: &mut BTreeSet<FileIdentity>,
) -> Option<()> {
    use std::os::unix::fs::MetadataExt;
    if !walked.insert(path.to_path_buf()) {
        return Some(());
    }
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(()),
        Err(_) => return None,
    };
    let kind = meta.file_type();
    if kind.is_symlink() {
        // One link at a time, each denied at its own path: a chain's middle link
        // (`~/aliases/current` between `auth.json` and `~/vault/token`) stays hidden even
        // once replaced by a regular file (#182). Where it leads is judged where it will
        // be when it leads nowhere yet.
        let hop = path.parent()?.join(std::fs::read_link(path).ok()?);
        let hop = match (hop.parent(), hop.file_name()) {
            (Some(parent), Some(name)) => orcharness_kernel_sandbox::resolve_existing(parent)
                .ok()?
                .join(name),
            _ => orcharness_kernel_sandbox::resolve_existing(&hop).ok()?,
        };
        targets.insert(hop.clone());
        return walk(&hop, targets, walked, aliases);
    }
    if kind.is_dir() {
        let mut complete = true;
        for entry in std::fs::read_dir(path).ok()? {
            complete &= match entry {
                Ok(entry) => walk(&entry.path(), targets, walked, aliases).is_some(),
                Err(_) => false,
            };
        }
        return complete.then_some(());
    }
    // Any other name of a hidden entry, a FIFO or a socket as much as a file, keeps the
    // home hidden (#184).
    if meta.nlink() != 1 {
        aliases.insert((meta.dev(), meta.ino()));
    }
    Some(())
}

#[cfg(unix)]
fn explicit_grant_contains_alias<'a>(
    roots: impl IntoIterator<Item = &'a Path>,
    aliases: &BTreeSet<FileIdentity>,
) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let mut pending = Vec::new();
    for root in roots {
        match std::fs::canonicalize(root) {
            Ok(path) => pending.push(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    let mut visited = BTreeSet::new();
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path)?;
        let identity = (meta.dev(), meta.ino());
        if aliases.contains(&identity) {
            return Ok(true);
        }
        // A symlink's target must be granted separately. A mounted directory may
        // appear more than once, including under itself.
        if meta.is_dir() && visited.insert(identity) {
            for entry in std::fs::read_dir(path)? {
                pending.push(entry?.path());
            }
        }
    }
    Ok(false)
}

/// Never asked: only Linux lets a kernel read the home.
#[cfg(not(unix))]
fn walk(
    _: &Path,
    _: &mut BTreeSet<PathBuf>,
    _: &mut BTreeSet<PathBuf>,
    _: &mut BTreeSet<FileIdentity>,
) -> Option<()> {
    None
}

#[cfg(not(unix))]
fn explicit_grant_contains_alias<'a>(
    _: impl IntoIterator<Item = &'a Path>,
    _: &BTreeSet<FileIdentity>,
) -> io::Result<bool> {
    Ok(false)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_hard_link_to_a_hidden_file_keeps_the_home_hidden_and_a_link_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        for folder in [".ssh", "dotfiles", "lab"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::write(home.join(".ssh/id_ed25519"), "key").unwrap();
        std::fs::write(home.join("dotfiles/config"), "host").unwrap();
        std::os::unix::fs::symlink(home.join("dotfiles/config"), home.join(".ssh/config")).unwrap();
        let access = HomeAccess {
            path: home.clone(),
            hidden: vec![home.join(".ssh"), home.join(".netrc")],
        };
        let config =
            orcharness_kernel_platform::canonicalize(home.join("dotfiles/config")).unwrap();
        assert_eq!(access.check(), Some(vec![config]));
        std::fs::hard_link(home.join(".ssh/id_ed25519"), home.join("lab/session")).unwrap();
        assert_eq!(access.check(), None);
    }

    #[test]
    fn every_link_of_a_chain_is_hidden_at_its_own_path() {
        let dir = tempfile::tempdir().unwrap();
        let home = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        for folder in [".codex", "aliases", "vault"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::fs::write(home.join("vault/token"), "token").unwrap();
        std::os::unix::fs::symlink(home.join("vault/token"), home.join("aliases/current")).unwrap();
        std::os::unix::fs::symlink("../aliases/current", home.join(".codex/auth.json")).unwrap();
        let access = HomeAccess {
            path: home.clone(),
            hidden: vec![home.join(".codex")],
        };
        assert_eq!(
            access.check(),
            Some(vec![home.join("aliases/current"), home.join("vault/token")])
        );
    }

    #[test]
    fn a_protected_files_second_name_refuses_an_explicit_worktree_grant() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let worktree = dir.path().join("worktree");
        std::fs::create_dir(&home).unwrap();
        std::fs::create_dir(&worktree).unwrap();
        let protected = home.join("fixture");
        std::fs::write(&protected, "sample").unwrap();
        let access = HomeAccess {
            path: home,
            hidden: vec![protected.clone()],
        };
        std::fs::hard_link(&protected, dir.path().join("elsewhere")).unwrap();
        assert_eq!(access.check_for_launch([worktree.as_path()]).unwrap(), None);
        std::fs::hard_link(&protected, worktree.join("fixture")).unwrap();
        assert_eq!(
            access
                .check_for_launch([worktree.as_path()])
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn a_hidden_fifo_with_another_name_keeps_the_home_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        for folder in [".config/secrets", "lab"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        let fifo = home.join(".config/secrets/pipe");
        let made = std::process::Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap();
        assert!(made.success());
        let access = HomeAccess {
            path: home.clone(),
            hidden: vec![home.join(".config/secrets")],
        };
        assert_eq!(access.check(), Some(vec![]));
        std::fs::hard_link(&fifo, home.join("lab/pipe")).unwrap();
        assert_eq!(access.check(), None);
    }
}
