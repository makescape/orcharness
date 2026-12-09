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
    /// the folders of termorcharness's data that hold logins and secrets. Also denied by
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
        // Where it leads, judged where it will be when it leads nowhere yet.
        let target = termorcharness_sandbox::resolve_existing(path).ok()?;
        targets.insert(target.clone());
        return walk(&target, targets, walked);
    }
    if kind.is_dir() {
        for entry in std::fs::read_dir(path).ok()? {
            walk(&entry.ok()?.path(), targets, walked)?;
        }
        return Some(());
    }
    (!kind.is_file() || meta.nlink() == 1).then_some(())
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
        let config = termorcharness_platform::canonicalize(home.join("dotfiles/config")).unwrap();
        assert_eq!(access.check(), Some(vec![config]));
        std::fs::hard_link(home.join(".ssh/id_ed25519"), home.join("lab/session")).unwrap();
        assert_eq!(access.check(), None);
    }
}
