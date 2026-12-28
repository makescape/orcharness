//! The repository of a linked git worktree, found without git and without trusting the
//! worktree's word.

use crate::GIT_ENTRY;
use std::path::{Path, PathBuf};

/// A path git wrote in a file is far shorter.
const MAX_LINE: u64 = 64 * 1024;

/// The git directory that the linked worktree `worktree` shares with its project, links
/// resolved: `worktree/.git` is then a file that names a folder of that directory's
/// `worktrees`, and git finds no repository in the worktree without reading it.
///
/// Whoever made the folder wrote that file (a cell, an archive), so its word opens
/// nothing: the folder it names must name this worktree back, in its `gitdir`, and what
/// is given is the repository that holds this folder, whole, where it really is. None of
/// the files read is a link, nor is what makes the repository one.
///
/// `None` too for a repository beneath the worktree, which reads it already and could put
/// a link in its place before the next launch, and for one around it (a bare repository
/// that holds its worktrees), which would open the others.
///
/// `None` on Windows: an AppContainer reads through rights written on the folder itself,
/// never tried on a repository orcharness was not given.
pub fn linked_repository(worktree: &Path) -> Option<PathBuf> {
    linked_directories(worktree).map(|(repository, _)| repository)
}

/// The same checked repository as [`linked_repository`], together with the
/// administrative directory which pointed back at this particular checkout.
pub fn linked_directories(worktree: &Path) -> Option<(PathBuf, PathBuf)> {
    if cfg!(windows) {
        return None;
    }
    let canonical = |path: &Path| orcharness_kernel_platform::canonicalize(path).ok();
    let worktree = canonical(worktree)?;
    let marker = worktree.join(GIT_ENTRY);
    let entry = canonical(&worktree.join(line(&marker)?.strip_prefix("gitdir: ")?))?;
    // A relative one is read from the folder of the file (`worktree.useRelativePaths`).
    let named = |file: &str| canonical(&entry.join(line(&entry.join(file))?));
    let worktrees = entry.parent().filter(|dir| dir.ends_with("worktrees"))?;
    let repository = worktrees.parent()?;
    let kind = |name: &str| std::fs::symlink_metadata(repository.join(name)).ok();
    let whole = kind("HEAD")?.is_file() && kind("objects")?.is_dir() && kind("refs")?.is_dir();
    (whole
        && named("gitdir")? == marker
        && named("commondir")? == repository
        && !repository.starts_with(&worktree)
        && !worktree.starts_with(repository))
    .then(|| (repository.to_path_buf(), entry.clone()))
}

/// The one line of a small regular file, never read through a link.
fn line(path: &Path) -> Option<String> {
    let info = std::fs::symlink_metadata(path).ok()?;
    let small = info.is_file() && info.len() <= MAX_LINE;
    let text = small.then(|| std::fs::read_to_string(path).ok())??;
    Some(text.trim_end_matches(['\n', '\r']).to_owned())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    /// A project and its worktree `work`, as `git worktree add` lays them out.
    struct Layout {
        _dir: tempfile::TempDir,
        root: PathBuf,
        work: PathBuf,
        repository: PathBuf,
        entry: PathBuf,
    }

    fn repository(at: &Path, worktree: &Path) -> PathBuf {
        let entry = at.join("worktrees/work");
        for folder in [&entry, &at.join("objects"), &at.join("refs")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(at.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(entry.join("commondir"), "../..\n").unwrap();
        let back = format!("{}\n", worktree.join(".git").display());
        std::fs::write(entry.join("gitdir"), back).unwrap();
        entry
    }

    impl Layout {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = orcharness_kernel_platform::canonicalize(dir.path()).unwrap();
            let (work, git) = (root.join("work"), root.join("project/.git"));
            std::fs::create_dir(&work).unwrap();
            let entry = repository(&git, &work);
            let layout = Self {
                _dir: dir,
                root,
                work,
                repository: git,
                entry,
            };
            layout.names(&layout.entry);
            layout
        }

        fn names(&self, entry: &Path) {
            let text = format!("gitdir: {}\n", entry.display());
            std::fs::write(self.work.join(".git"), text).unwrap();
        }
    }

    #[test]
    fn a_linked_worktree_leads_to_its_repository() {
        let at = Layout::new();
        assert_eq!(linked_repository(&at.work), Some(at.repository.clone()));
        // Named through a link, the repository is given where it is.
        symlink(&at.root, at.root.join("alias")).unwrap();
        at.names(&at.root.join("alias/project/.git/worktrees/work"));
        let alias = at.root.join("alias/work");
        assert_eq!(linked_repository(&alias), Some(at.repository.clone()));
        // `worktree.useRelativePaths`.
        at.names(Path::new("../project/.git/worktrees/work"));
        std::fs::write(at.entry.join("gitdir"), "../../../../work/.git\n").unwrap();
        assert_eq!(linked_repository(&at.work), Some(at.repository.clone()));
        // Neither an ordinary repository, nor a folder, nor a folder that is gone.
        for other in ["project", ".", "absent"] {
            assert_eq!(linked_repository(&at.root.join(other)), None, "{other}");
        }
    }

    #[test]
    fn a_repository_that_does_not_name_the_worktree_back_is_not_given() {
        let at = Layout::new();
        let elsewhere = format!("{}\n", at.root.join("other/.git").display());
        for (what, text) in [("another worktree", elsewhere.as_str()), ("nothing", "")] {
            std::fs::write(at.entry.join("gitdir"), text).unwrap();
            assert_eq!(linked_repository(&at.work), None, "{what}");
        }
        std::fs::remove_file(at.entry.join("gitdir")).unwrap();
        assert_eq!(linked_repository(&at.work), None, "no word at all");
        // Any folder, a secret one, the repository itself, a file that is no repository's.
        let secret = at.root.join("secret");
        std::fs::create_dir(&secret).unwrap();
        for forged in [&secret, &at.repository, &at.root.join("absent")] {
            at.names(forged);
            assert_eq!(linked_repository(&at.work), None, "{}", forged.display());
        }
    }

    /// Made in the worktree, where a cell writes, an entry names it back at will: nothing
    /// outside the worktree is given on its word.
    #[test]
    fn an_entry_made_in_the_worktree_opens_nothing() {
        let at = Layout::new();
        let forged = repository(&at.work.join("fake"), &at.work);
        at.names(&forged);
        assert_eq!(linked_repository(&at.work), None, "already readable");
        let secret = at.root.join("secret");
        std::fs::create_dir(&secret).unwrap();
        std::fs::write(forged.join("commondir"), secret.to_str().unwrap()).unwrap();
        assert_eq!(linked_repository(&at.work), None, "its commondir");
        // Links to a folder that has not the shape of a repository.
        let fake = at.work.join("linked");
        std::fs::create_dir(&fake).unwrap();
        symlink(&secret, fake.join("worktrees")).unwrap();
        std::fs::create_dir(secret.join("work")).unwrap();
        at.names(&fake.join("worktrees/work"));
        assert_eq!(linked_repository(&at.work), None, "through a link");
    }

    #[test]
    fn no_link_is_followed_out_of_the_repository() {
        // The worktree's own `.git`.
        let at = Layout::new();
        std::fs::rename(at.work.join(".git"), at.root.join("marker")).unwrap();
        symlink(at.root.join("marker"), at.work.join(".git")).unwrap();
        assert_eq!(linked_repository(&at.work), None, ".git");
        // What says that it is a repository, and that it holds this worktree.
        for name in [
            "HEAD",
            "objects",
            "refs",
            "worktrees/work/gitdir",
            "worktrees/work/commondir",
        ] {
            let at = Layout::new();
            let moved = at.root.join("moved");
            std::fs::rename(at.repository.join(name), &moved).unwrap();
            symlink(&moved, at.repository.join(name)).unwrap();
            assert_eq!(linked_repository(&at.work), None, "{name}");
        }
        // Another repository's entry behind a link: that repository does not hold this one.
        let at = Layout::new();
        let other = at.root.join("other/.git");
        repository(&other, &at.root.join("else"));
        std::fs::remove_dir_all(other.join("worktrees/work")).unwrap();
        symlink(&at.entry, other.join("worktrees/work")).unwrap();
        at.names(&other.join("worktrees/work"));
        assert_eq!(linked_repository(&at.work), Some(at.repository.clone()));
    }

    #[test]
    fn a_repository_around_its_worktrees_is_not_given() {
        let at = Layout::new();
        let bare = at.root.join("bare");
        let inside = bare.join("main");
        std::fs::create_dir_all(&inside).unwrap();
        let entry = repository(&bare, &inside);
        let text = format!("gitdir: {}\n", entry.display());
        std::fs::write(inside.join(".git"), text).unwrap();
        assert_eq!(linked_repository(&inside), None);
    }
}
