//! The ignored files of a worktree, read one by one: git says that `node_modules/` is
//! ignored, not what is in it. Their size by folder tells a user what a release frees; what
//! may not go with it (private files, repositories) is told apart; and a mark of each file
//! says later whether anything appeared or changed since.

use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

/// The ignored files of one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IgnoredGroup {
    /// The folder, with a final `/`; `./` for the root of the worktree.
    pub path: String,
    /// The folder is ignored whole; otherwise, only the files counted here are.
    pub whole: bool,
    /// Files in it, at any depth, links included.
    pub files: u64,
    /// The sum of their lengths.
    pub bytes: u64,
}

/// A file by its path and by its state, both as digests: a hundred thousand of them are kept
/// while a preview waits for its confirmation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Mark {
    path: u64,
    state: u64,
}

/// Every ignored file of a worktree. Two equal ones: none appeared, went or changed.
#[derive(Debug, Clone, Default)]
pub struct Ignored {
    /// By folder, the largest first.
    pub groups: Vec<IgnoredGroup>,
    /// Files that hold secrets, by the caller's rule.
    pub private: Vec<String>,
    /// Folders with a repository of their own: its commits may be nowhere else.
    pub repositories: Vec<String>,
    /// Folders that cannot be read: what they hold is not known.
    pub unread: Vec<String>,
    marks: Vec<Mark>,
    /// The name of each mark, until [`Self::forget_names`].
    names: Vec<String>,
}

impl PartialEq for Ignored {
    fn eq(&self, other: &Self) -> bool {
        self.marks == other.marks
            && self.private == other.private
            && self.repositories == other.repositories
            && self.unread == other.unread
    }
}

impl Eq for Ignored {}

/// What changed between two readings.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct IgnoredDrift {
    /// Files that were not there.
    pub new: Vec<String>,
    /// Files that are not the same.
    pub changed: Vec<String>,
    /// How many are gone: their names were not kept.
    pub gone: usize,
}

fn digest(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// Its length, its date, and the file itself where the system numbers them: a file replaced
/// under an older date is another one. Moving the folder above changes none.
fn state(meta: &std::fs::Metadata, target: Option<&Path>) -> u64 {
    let at = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok());
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(meta);
    #[cfg(not(unix))]
    let number = 0u64;
    digest((meta.len(), at, number, target))
}

struct Reading<'a> {
    root: &'a Path,
    private: &'a dyn Fn(&str) -> bool,
    found: Ignored,
    marked: Vec<(Mark, String)>,
}

/// A path of the worktree as git writes it, whatever the system.
fn named(path: &Path) -> String {
    let parts: Vec<_> = path.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}

impl Reading<'_> {
    fn file(&mut self, path: &Path, meta: &std::fs::Metadata, group: &mut IgnoredGroup) {
        let name = named(path);
        // A link is never followed: it is removed, not what it names, and so is never private.
        let link = meta.file_type().is_symlink();
        let target = link
            .then(|| std::fs::read_link(self.root.join(path)).ok())
            .flatten();
        group.files += 1;
        group.bytes += meta.len();
        if !link && (self.private)(&name) {
            self.found.private.push(name.clone());
        }
        let mark = Mark {
            path: digest(&name),
            state: state(meta, target.as_deref()),
        };
        self.marked.push((mark, name));
    }

    fn folder(&mut self, path: PathBuf, group: &mut IgnoredGroup) {
        let mut folders = vec![path];
        while let Some(folder) = folders.pop() {
            let Ok(entries) = std::fs::read_dir(self.root.join(&folder)) else {
                self.found.unread.push(format!("{}/", named(&folder)));
                continue;
            };
            for entry in entries {
                let read = entry.and_then(|entry| Ok((entry.file_name(), entry.metadata()?)));
                let (name, meta) = match read {
                    Ok(read) => read,
                    // Gone since it was listed: another reading says what is there.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    Err(_) => {
                        self.found.unread.push(format!("{}/", named(&folder)));
                        continue;
                    }
                };
                let path = folder.join(&name);
                if name == ".git" {
                    self.found.repositories.push(format!("{}/", named(&folder)));
                    self.file(&path, &meta, group);
                } else if meta.is_dir() {
                    folders.push(path);
                } else {
                    self.file(&path, &meta, group);
                }
            }
        }
    }
}

impl Ignored {
    /// Reads `entries`, the ignored paths git named under `root`. `private` judges a path.
    pub(crate) fn read(root: &Path, entries: &[PathBuf], private: &dyn Fn(&str) -> bool) -> Self {
        let mut reading = Reading {
            root,
            private,
            found: Self::default(),
            marked: Vec::new(),
        };
        // Loose files, by the folder they are in.
        let mut loose: BTreeMap<String, IgnoredGroup> = BTreeMap::new();
        let group = |path: String, whole| IgnoredGroup {
            path,
            whole,
            files: 0,
            bytes: 0,
        };
        for entry in entries {
            // Without the final `/` git gives a folder, which would follow a link.
            let entry: PathBuf = entry.components().collect();
            let Ok(meta) = std::fs::symlink_metadata(root.join(&entry)) else {
                continue;
            };
            if meta.is_dir() {
                let mut whole = group(format!("{}/", named(&entry)), true);
                reading.folder(entry, &mut whole);
                reading.found.groups.push(whole);
            } else {
                let above = match entry.parent().map(named).filter(|above| !above.is_empty()) {
                    Some(above) => format!("{above}/"),
                    None => "./".to_owned(),
                };
                let files = loose
                    .entry(above.clone())
                    .or_insert_with(|| group(above, false));
                reading.file(&entry, &meta, files);
            }
        }
        let Reading {
            mut found,
            mut marked,
            ..
        } = reading;
        found.groups.extend(loose.into_values());
        found
            .groups
            .sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
        for list in [
            &mut found.private,
            &mut found.repositories,
            &mut found.unread,
        ] {
            list.sort();
            list.dedup();
        }
        marked.sort();
        (found.marks, found.names) = marked.into_iter().unzip();
        found
    }

    /// Files, all folders together.
    pub fn files(&self) -> u64 {
        self.marks.len() as u64
    }

    /// The sum of their lengths.
    pub fn bytes(&self) -> u64 {
        self.groups.iter().map(|group| group.bytes).sum()
    }

    /// Keeps the marks alone, enough to compare a later reading with this one.
    pub fn forget_names(&mut self) {
        self.names = Vec::new();
    }

    /// What this reading has that `seen` had not. Both are sorted by path.
    pub fn since(&self, seen: &Self) -> IgnoredDrift {
        let mut drift = IgnoredDrift::default();
        let mut before = seen.marks.iter().peekable();
        for (at, mark) in self.marks.iter().enumerate() {
            let name = || self.names.get(at).cloned().unwrap_or_default();
            while before.next_if(|old| old.path < mark.path).is_some() {
                drift.gone += 1;
            }
            match before.next_if(|old| old.path == mark.path) {
                None => drift.new.push(name()),
                Some(old) if old.state != mark.state => drift.changed.push(name()),
                Some(_) => {}
            }
        }
        drift.gone += before.count();
        drift.new.sort();
        drift.changed.sort();
        drift
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, name: &str, content: &str) {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn read(root: &Path, entries: &[&str]) -> Ignored {
        let entries: Vec<_> = entries.iter().map(PathBuf::from).collect();
        Ignored::read(root, &entries, &|path| path.ends_with(".env"))
    }

    #[test]
    fn files_are_grouped_by_folder_with_their_size() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "node_modules/a/index.js", "12345");
        write(root, "node_modules/b/deep/index.js", "123");
        write(root, "logs/one.log", "1");
        write(root, "logs/two.log", "22");
        write(root, "logs/kept.txt", "tracked, and not counted");
        write(root, "debug.log", "4444");
        let found = read(
            root,
            &["node_modules/", "logs/one.log", "logs/two.log", "debug.log"],
        );
        let groups: Vec<_> = found
            .groups
            .iter()
            .map(|g| (g.path.as_str(), g.whole, g.files, g.bytes))
            .collect();
        assert_eq!(
            groups,
            [
                ("node_modules/", true, 2, 8),
                ("./", false, 1, 4),
                ("logs/", false, 2, 3),
            ]
        );
        assert_eq!((found.files(), found.bytes()), (5, 15));
    }

    #[test]
    fn private_files_and_repositories_are_told_apart_at_any_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".env", "x");
        write(root, "local/deploy/prod/.env", "x");
        write(root, "local/clone/.git/HEAD", "ref: refs/heads/main");
        write(root, "local/linked/.git", "gitdir: elsewhere");
        let found = read(root, &[".env", "local/"]);
        assert_eq!(found.private, [".env", "local/deploy/prod/.env"]);
        assert_eq!(found.repositories, ["local/clone/", "local/linked/"]);
    }

    /// What git still calls `cache/` is not the same any more.
    #[test]
    fn a_file_that_appears_changes_or_goes_is_seen_inside_an_ignored_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for name in ["cache/a", "cache/b", "cache/c"] {
            write(root, name, "same");
        }
        let mut seen = read(root, &["cache/"]);
        seen.forget_names();
        let again = read(root, &["cache/"]);
        assert_eq!(again, seen);
        assert_eq!(again.since(&seen), IgnoredDrift::default());
        write(root, "cache/deep/new", "work");
        write(root, "cache/b", "longer than before");
        std::fs::remove_file(root.join("cache/c")).unwrap();
        let now = read(root, &["cache/"]);
        assert_ne!(now, seen);
        assert_eq!(
            now.since(&seen),
            IgnoredDrift {
                new: vec!["cache/deep/new".into()],
                changed: vec!["cache/b".into()],
                gone: 1,
            }
        );
    }

    /// Same length, same date: another file all the same. And a move is not a change.
    #[cfg(unix)]
    #[test]
    fn a_file_replaced_under_its_date_is_seen_and_a_moved_worktree_is_the_same() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("here");
        write(&root, "cache/a", "one");
        let seen = read(&root, &["cache/"]);
        let there = dir.path().join("there");
        std::fs::rename(&root, &there).unwrap();
        assert_eq!(read(&there, &["cache/"]), seen);
        let path = there.join("cache/a");
        let date = std::fs::metadata(&path).unwrap().modified().unwrap();
        write(&there, "cache/fresh", "two");
        std::fs::File::options()
            .write(true)
            .open(there.join("cache/fresh"))
            .unwrap()
            .set_modified(date)
            .unwrap();
        std::fs::rename(there.join("cache/fresh"), &path).unwrap();
        assert_eq!(read(&there, &["cache/"]).since(&seen).changed, ["cache/a"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_not_followed_and_an_unread_folder_is_said() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("root");
        let elsewhere = dir.path().join("elsewhere");
        write(&elsewhere, "big", &"x".repeat(10_000));
        write(&root, "cache/a", "1");
        std::os::unix::fs::symlink(&elsewhere, root.join("cache/link")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, root.join("modules")).unwrap();
        let found = read(&root, &["cache/", "modules"]);
        assert_eq!(found.files(), 3);
        write(&elsewhere, ".env", "x");
        std::os::unix::fs::symlink(elsewhere.join(".env"), root.join(".env")).unwrap();
        assert_eq!(
            read(&root, &[".env"]).private,
            [""; 0],
            "the file itself stays where it is"
        );
        assert!(found.bytes() < 1_000, "{}", found.bytes());
        let closed = root.join("cache/closed");
        std::fs::create_dir(&closed).unwrap();
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o000)).unwrap();
        let found = read(&root, &["cache/"]);
        std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(0o700)).unwrap();
        // Root reads everything (some containers): nothing to say then.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(found.unread, ["cache/closed/"]);
        }
    }
}
