//! The user's home as a sandboxed kernel reads it (Linux, issue #179): readable but for
//! the hidden paths in it, and only while no hidden file has another name.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The home a sandboxed kernel reads, and the hidden paths whose files are checked at
/// each launch ([`HomeAccess::check`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeAccess {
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
        let mut targets = BTreeSet::new();
        let mut walked = BTreeSet::new();
        for path in &self.hidden {
            walk(path, &mut targets, &mut walked)?;
        }
        Some(targets.into_iter().collect())
    }
}

#[cfg(unix)]
fn walk(
    path: &Path,
    targets: &mut BTreeSet<PathBuf>,
    walked: &mut BTreeSet<PathBuf>,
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
        return walk(&hop, targets, walked);
    }
    if kind.is_dir() {
        for entry in std::fs::read_dir(path).ok()? {
            walk(&entry.ok()?.path(), targets, walked)?;
        }
        return Some(());
    }
    // Any other name of a hidden entry, a FIFO or a socket as much as a file, keeps the
    // home hidden (#184).
    (meta.nlink() == 1).then_some(())
}

/// Never asked: only Linux lets a kernel read the home.
#[cfg(not(unix))]
fn walk(_: &Path, _: &mut BTreeSet<PathBuf>, _: &mut BTreeSet<PathBuf>) -> Option<()> {
    None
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
