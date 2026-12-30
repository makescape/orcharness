//! The copy of a package taken before it is read: its files, bounded in count, depth and size,
//! and the digest an approval is bound to. An orchestration package and an extension
//! ([`crate::harness::extensions`]) are captured alike, each within its own [`Limits`].
use super::Manifest;
use crate::harness::fs::{list_beneath, read_package_entry, EntryKind};
use crate::harness::trust::declare::{listing_digest, sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

/// What a capture takes at most, and what its messages call the package.
#[derive(Debug, Clone, Copy)]
pub(in crate::harness) struct Limits {
    pub noun: &'static str,
    pub entries: usize,
    pub depth: usize,
    pub files: usize,
    pub file: usize,
    pub bytes: usize,
    /// Written by somebody the user does not know: a name that hides something, and a file that
    /// is not all there, are refused too.
    pub foreign: bool,
    /// A folder the user works in: the `.git` at its root is no part of what it holds.
    pub checkout: bool,
}

const SYSTEM: Limits = Limits {
    noun: "system",
    entries: 512,
    depth: 12,
    files: 256,
    file: 256 * 1024,
    bytes: 4 * 1024 * 1024,
    foreign: false,
    checkout: false,
};

struct Kept {
    bytes: Vec<u8>,
    executable: bool,
}

/// Bounded snapshot of a package's regular files.
pub struct Snapshot {
    files: BTreeMap<String, Kept>,
    bytes: usize,
    entries: usize,
    limits: Limits,
}

impl Snapshot {
    /// Walk from the filesystem root so the selected folder and its parents
    /// are subject to the same no-follow rules as files inside the package.
    pub fn capture(path: &Path) -> Result<Self, String> {
        Self::capture_within(path, SYSTEM)
    }

    /// [`Snapshot::capture`], within the limits of another kind of package.
    pub(in crate::harness) fn capture_within(path: &Path, limits: Limits) -> Result<Self, String> {
        let noun = limits.noun;
        let invalid = || format!("Invalid {noun} path");
        if !path.is_absolute() || path.components().any(|part| part == Component::ParentDir) {
            return Err(format!(
                "The {noun} path must be absolute and without a parent (..)"
            ));
        }
        let root = path.ancestors().last().ok_or_else(invalid)?;
        let relative = path.strip_prefix(root).map_err(|_| invalid())?;
        if relative.as_os_str().is_empty() {
            return Err(format!("Choose a {noun} folder below the volume root"));
        }
        let prefix = relative
            .components()
            .map(|part| match part {
                Component::Normal(name) => name.to_str().filter(|name| !name.contains('\\')),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()
            .ok_or_else(invalid)?
            .join("/");
        let mut snapshot = Self::empty(limits);
        snapshot.walk(root, &prefix, "", 0)?;
        snapshot.settled()
    }

    /// [`Snapshot::capture_within`] a folder the harness made itself: its parents are not walked
    /// again for each file, which is most of the time of a small package.
    pub(in crate::harness) fn capture_own(folder: &Path, limits: Limits) -> Result<Self, String> {
        let mut snapshot = Self::empty(limits);
        snapshot.walk(folder, "", "", 0)?;
        snapshot.settled()
    }

    fn empty(limits: Limits) -> Self {
        Self {
            files: BTreeMap::new(),
            bytes: 0,
            entries: 0,
            limits,
        }
    }

    /// The snapshot of files read elsewhere, `(path, bytes, executable)`, within the same limits
    /// as those of a folder.
    pub(in crate::harness) fn of_files(
        files: impl IntoIterator<Item = (String, Vec<u8>, bool)>,
        limits: Limits,
    ) -> Result<Self, String> {
        let mut snapshot = Self::empty(limits);
        for (path, bytes, executable) in files {
            let parts: Vec<&str> = path.split('/').collect();
            if parts.len() > limits.depth + 1 {
                return Err(format!(
                    "{path}: folder depth greater than {}",
                    limits.depth
                ));
            }
            for part in &parts {
                snapshot.check_name(part, &path)?;
            }
            snapshot.keep(path, bytes, executable)?;
        }
        snapshot.settled()
    }

    /// Two paths that one folder of this machine may not hold apart.
    fn settled(self) -> Result<Self, String> {
        if self.limits.foreign {
            let mut seen = BTreeSet::new();
            for path in self.files.keys() {
                if !seen.insert(path.to_lowercase()) {
                    return Err(format!("{path}: another file has this name in other cases"));
                }
            }
        }
        Ok(self)
    }

    /// Reads and validates `system.json` against the captured files.
    pub fn manifest(&self) -> Result<Manifest, String> {
        Manifest::read(self)
    }

    /// Returns the deterministic digest of the package paths and contents.
    pub fn digest(&self) -> String {
        let listing: Vec<_> = self
            .files
            .iter()
            .map(|(path, file)| (path.clone(), sha256(&file.bytes)))
            .collect();
        listing_digest(&listing)
    }

    /// [`Snapshot::digest`] of an extension, whose servers may be files it runs: the right to run
    /// each one counts too. Never that of a system, whose bindings hold the other one.
    pub(in crate::harness) fn run_digest(&self) -> String {
        let listing: Vec<_> = self
            .files
            .iter()
            .map(|(path, file)| {
                let run = if file.executable { "x" } else { "-" };
                (format!("{run} {path}"), sha256(&file.bytes))
            })
            .collect();
        listing_digest(&listing)
    }

    /// Whether the owner of the file `path` may run it.
    pub(in crate::harness) fn executable(&self, path: &str) -> bool {
        self.files.get(path).is_some_and(|file| file.executable)
    }

    /// Bytes of all its files.
    pub(in crate::harness) fn size(&self) -> usize {
        self.bytes
    }

    /// Iterates the immutable package files in sorted path order.
    pub fn files(&self) -> impl Iterator<Item = (&str, &[u8])> {
        self.files
            .iter()
            .map(|(path, file)| (path.as_str(), file.bytes.as_slice()))
    }

    /// Reads a named package file as UTF-8 text or returns a validation error.
    pub fn text(&self, path: &str) -> Result<&str, String> {
        let file = self
            .files
            .get(path)
            .ok_or_else(|| format!("{path} is missing from the {}", self.limits.noun))?;
        std::str::from_utf8(&file.bytes).map_err(|_| format!("{path} must be UTF-8"))
    }

    pub(in crate::harness) fn contains(&self, path: &str) -> bool {
        self.files.contains_key(path)
    }

    fn walk(&mut self, root: &Path, prefix: &str, dir: &str, depth: usize) -> Result<(), String> {
        let Limits {
            noun,
            entries: most,
            depth: deepest,
            checkout,
            ..
        } = self.limits;
        if depth > deepest {
            return Err(format!("{dir}: folder depth greater than {deepest}"));
        }
        let source = match (prefix.is_empty(), dir.is_empty()) {
            (true, _) => dir.to_owned(),
            (_, true) => prefix.to_owned(),
            _ => format!("{prefix}/{dir}"),
        };
        let (entries, more) = list_beneath(root, &source, most - self.entries)
            .map_err(|error| format!("{source}: {error}"))?;
        if more {
            return Err(format!("The {noun} exceeds {most} entries"));
        }
        self.entries += entries.len();
        for entry in entries {
            if checkout && dir.is_empty() && entry.name == ".git" {
                continue;
            }
            self.check_name(&entry.name, &source)?;
            let path = if dir.is_empty() {
                entry.name
            } else {
                format!("{dir}/{}", entry.name)
            };
            match entry.kind {
                EntryKind::Link => return Err(format!("{path} is a link")),
                EntryKind::Dir => self.walk(root, prefix, &path, depth + 1)?,
                EntryKind::File => self.capture_file(root, prefix, path)?,
            }
        }
        Ok(())
    }

    fn check_name(&self, name: &str, place: &str) -> Result<(), String> {
        if name.contains(['\\', '\u{fffd}']) || name.chars().any(char::is_control) {
            return Err(format!("{place}: invalid file name"));
        }
        if !self.limits.foreign {
            return Ok(());
        }
        let shown = orcharness_kernel_mcp::redact::printable(name);
        if shown != name {
            return Err(format!(
                "{shown}: a file name with characters that do not show"
            ));
        }
        if matches!(name, "" | "." | "..") || name.eq_ignore_ascii_case(".git") {
            return Err(format!("{place}: invalid file name"));
        }
        Ok(())
    }

    fn capture_file(&mut self, root: &Path, prefix: &str, path: String) -> Result<(), String> {
        self.room(&path)?;
        let limit = self.limits.file.min(self.limits.bytes - self.bytes);
        let source = match prefix.is_empty() {
            true => path.clone(),
            false => format!("{prefix}/{path}"),
        };
        let file = read_package_entry(root, &source, limit as u64)
            .map_err(|error| format!("{path}: {error}"))?;
        if file.cut {
            return Err(self.too_big(&path));
        }
        self.keep(path, file.bytes, file.executable)
    }

    fn room(&self, path: &str) -> Result<(), String> {
        let Limits { noun, files, .. } = self.limits;
        match (self.files.len() == files, self.limits.foreign) {
            (false, _) => Ok(()),
            (true, true) => Err(format!("{path}: more than {files} files")),
            (true, false) => Err(format!("The {noun} exceeds {files} files")),
        }
    }

    fn too_big(&self, path: &str) -> String {
        let noun = self.limits.noun;
        format!("{path}: maximum file or {noun} size exceeded")
    }

    fn keep(&mut self, path: String, bytes: Vec<u8>, executable: bool) -> Result<(), String> {
        self.room(&path)?;
        if bytes.len() > self.limits.file || bytes.len() > self.limits.bytes - self.bytes {
            return Err(self.too_big(&path));
        }
        if self.limits.foreign && orcharness_kernel_git::fetch_tree::lfs_pointer(&bytes) {
            return Err(format!("{path}: a file kept by Git LFS, which is not read"));
        }
        self.bytes += bytes.len();
        self.files.insert(path, Kept { bytes, executable });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bindings kept on disk name this digest: another one would leave every system out.
    #[test]
    fn a_system_digest_does_not_change() {
        let dir = tempfile::tempdir().unwrap();
        let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
        std::fs::create_dir(root.join("skills")).unwrap();
        std::fs::write(root.join("system.json"), "{}").unwrap();
        std::fs::write(root.join("skills/run.sh"), "#!/bin/sh\n").unwrap();
        let digest = || Snapshot::capture(&root).unwrap().digest();
        let expected = "1f1b5bc129b343f02ede304c6fafbda802c23d50bb5969865c01d39024835ac1";
        assert_eq!(digest(), expected);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let run = root.join("skills/run.sh");
            let before = Snapshot::capture(&root).unwrap().run_digest();
            std::fs::set_permissions(&run, PermissionsExt::from_mode(0o755)).unwrap();
            assert_eq!(digest(), expected);
            assert_ne!(Snapshot::capture(&root).unwrap().run_digest(), before);
        }
    }
}
