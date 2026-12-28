//! A folder of a task, for the explorer beside the thread: listed in the
//! task's folder as it is now, on the machine that holds it. The same rules as
//! the preview of a file (`files`): nothing outside that folder, never `.git`,
//! and a link is shown as one, never followed.
use crate::files::{is_git_dir, relative_path, task_folder};
use ignore::gitignore::{Gitignore, GitignoreBuilder};
use orcharness_kernel_core::harness::{list_beneath, read_beneath, EntryKind};
use orcharness_kernel_store::journal::Journal;
use std::io::ErrorKind;
use std::path::Path;

/// Entries of a folder at most; beyond, the explorer says the list is cut.
pub const MAX_ENTRIES: usize = 2000;
/// A `.gitignore` past this size is not one a person wrote: it is skipped.
const MAX_IGNORE_BYTES: u64 = 256 * 1024;

pub use orcharness_rpc::files::{DirEntry, Kind, TaskDir};

/// The folder asked, relative to the task's folder: `""` is the folder itself,
/// an absolute path is accepted inside it, and nothing else.
fn folder_path(asked: &str, roots: &[&str]) -> Result<String, String> {
    let outside = || format!("{asked} is outside the task folder");
    let path = relative_path(asked, roots).ok_or_else(outside)?;
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        return Ok(String::new());
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|part| part.is_empty() || *part == "." || *part == "..")
    {
        return Err(outside());
    }
    if parts.iter().any(|part| is_git_dir(part)) {
        return Err("the .git folder is not shown".into());
    }
    Ok(path.to_string())
}

fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_string()
    } else {
        format!("{folder}/{name}")
    }
}

/// The `.gitignore` of `folder`, read like any file of the task: a link is
/// not followed (git 2.32 and later do not follow it either).
fn gitignore(root: &Path, folder: &str) -> Option<Gitignore> {
    let (data, cut) = read_beneath(root, &join(folder, ".gitignore"), MAX_IGNORE_BYTES).ok()?;
    if cut {
        return None;
    }
    let mut builder = GitignoreBuilder::new(root.join(folder));
    for line in String::from_utf8_lossy(&data).lines() {
        // A pattern git would reject is skipped by git too.
        let _ = builder.add_line(None, line);
    }
    builder.build().ok()
}

/// The `.gitignore` files from the task's folder down to `folder`, each with
/// the folder it applies from, and the user's global excludes.
struct Ignores {
    levels: Vec<(String, Gitignore)>,
    global: Gitignore,
}

impl Ignores {
    fn load(root: &Path, folder: &str, global: Gitignore) -> Self {
        let mut prefixes = vec![String::new()];
        if !folder.is_empty() {
            let mut current = String::new();
            for part in folder.split('/') {
                current = join(&current, part);
                prefixes.push(current.clone());
            }
        }
        let levels = prefixes
            .into_iter()
            .filter_map(|prefix| gitignore(root, &prefix).map(|found| (prefix, found)))
            .collect();
        Ignores { levels, global }
    }

    /// As git: the deepest `.gitignore` that says something wins, then the
    /// global excludes. Only the files above `path` apply to it.
    fn ignored(&self, path: &str, is_dir: bool) -> bool {
        for (folder, matcher) in self.levels.iter().rev() {
            let Some(inside) = (if folder.is_empty() {
                Some(path)
            } else {
                path.strip_prefix(folder.as_str())
                    .and_then(|rest| rest.strip_prefix('/'))
            }) else {
                continue;
            };
            let found = matcher.matched(inside, is_dir);
            if found.is_ignore() {
                return true;
            }
            if found.is_whitelist() {
                return false;
            }
        }
        self.global.matched(path, is_dir).is_ignore()
    }

    /// A folder inside an ignored one is ignored, whatever its own rules say.
    fn folder_ignored(&self, folder: &str) -> bool {
        let mut current = String::new();
        !folder.is_empty()
            && folder.split('/').any(|part| {
                current = join(&current, part);
                self.ignored(&current, true)
            })
    }
}

fn order(a: &DirEntry, b: &DirEntry) -> std::cmp::Ordering {
    let rank = |entry: &DirEntry| entry.kind != Kind::Dir;
    rank(a)
        .cmp(&rank(b))
        .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        .then_with(|| a.name.cmp(&b.name))
}

/// Lists a task directory after resolving it within the task's worktree.
pub fn list_task_dir(journal: &Journal, task_id: &str, asked: &str) -> Result<TaskDir, String> {
    list_with(journal, task_id, asked, Gitignore::global().0, false)
}

pub(crate) fn list_for_index(
    journal: &Journal,
    task_id: &str,
    asked: &str,
) -> Result<TaskDir, String> {
    list_with(journal, task_id, asked, Gitignore::global().0, true)
}

/// `global`: the user's excludes, given apart so that a test does not read them.
fn list_with(
    journal: &Journal,
    task_id: &str,
    asked: &str,
    global: Gitignore,
    for_index: bool,
) -> Result<TaskDir, String> {
    let (worktree, repo) = task_folder(journal, task_id)?;
    let path = folder_path(asked, &[&worktree, &repo])?;
    let root = Path::new(&worktree);
    // An indexer may have queued this path before an ancestor became a
    // repository. Check each level before descending or loading its ignores.
    // A linked checkout's marker can be a file. A cut list can miss it.
    let mut ancestors = path.match_indices('/').map(|(i, _)| &path[..i]);
    let (found, more) = loop {
        let folder = if for_index { ancestors.next() } else { None };
        let current = folder.unwrap_or(&path);
        let listing = list_beneath(root, current, MAX_ENTRIES + 1).map_err(|e| {
            let shown = if current.is_empty() { "." } else { current };
            match e.kind() {
                ErrorKind::NotFound => format!("{shown} does not exist in the task folder"),
                _ => format!("{shown}: {e}"),
            }
        })?;
        if !for_index || current.is_empty() {
            break listing;
        }
        let boundary = listing.0.iter().any(|entry| is_git_dir(&entry.name));
        if boundary || listing.1 {
            return Ok(TaskDir {
                path,
                entries: Vec::new(),
                truncated: !boundary,
            });
        }
        if folder.is_none() {
            break listing;
        }
    };
    let ignores = Ignores::load(root, &path, global);
    let all_ignored = ignores.folder_ignored(&path);
    let mut entries: Vec<DirEntry> = found
        .into_iter()
        .filter(|entry| !is_git_dir(&entry.name))
        .map(|entry| {
            let kind = match entry.kind {
                EntryKind::Dir => Kind::Dir,
                EntryKind::File => Kind::File,
                EntryKind::Link => Kind::Symlink,
            };
            let entry_path = join(&path, &entry.name);
            DirEntry {
                ignored: all_ignored || ignores.ignored(&entry_path, kind == Kind::Dir),
                name: entry.name,
                path: entry_path,
                kind,
            }
        })
        .collect();
    let truncated = more || entries.len() > MAX_ENTRIES;
    entries.truncate(MAX_ENTRIES);
    entries.sort_by(order);
    Ok(TaskDir {
        path,
        entries,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn journal_with(worktree: &Path) -> (tempfile::TempDir, Journal) {
        let dir = tempfile::tempdir().unwrap();
        let journal = Journal::open(dir.path().join("journal.sqlite3")).unwrap();
        journal
            .append(
                "desk-task",
                None,
                "task.created",
                json!({ "worktree": worktree.to_str().unwrap(), "repo": "/lab/project" }),
            )
            .unwrap();
        (dir, journal)
    }

    fn list(journal: &Journal, asked: &str) -> Result<TaskDir, String> {
        list_with(journal, "desk-task", asked, Gitignore::empty(), false)
    }

    fn names(dir: &TaskDir) -> Vec<(&str, Kind, bool)> {
        dir.entries
            .iter()
            .map(|e| (e.name.as_str(), e.kind, e.ignored))
            .collect()
    }

    #[test]
    fn automatic_discovery_stops_at_repository_boundaries() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        std::fs::create_dir(root.join(".git")).unwrap();
        for dir in ["ordinary", "copy", "separate"] {
            std::fs::create_dir(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("note.txt"), "not loaded").unwrap();
        }
        std::fs::create_dir(root.join("separate/.git")).unwrap();
        std::fs::write(root.join("copy/.git"), "gitdir: unavailable").unwrap();
        let (_data, journal) = journal_with(root);
        let index = |asked: &str| {
            list_with(&journal, "desk-task", asked, Gitignore::empty(), true).unwrap()
        };
        assert_eq!(names(&index("")).len(), 3);
        assert_eq!(names(&index("ordinary")), [("note.txt", Kind::File, false)]);
        for dir in ["copy", "separate"] {
            let walked = index(dir);
            assert!(walked.entries.is_empty() && !walked.truncated);
            assert_eq!(
                names(&list(&journal, dir).unwrap()),
                [("note.txt", Kind::File, false)]
            );
            // A directory queued during an earlier listing may since have
            // become part of a separate repository.
            let child = format!("{dir}/src");
            std::fs::create_dir(root.join(&child)).unwrap();
            std::fs::write(root.join(&child).join("inner.txt"), "not loaded").unwrap();
            assert!(index(&child).entries.is_empty());
            assert_eq!(names(&list(&journal, &child).unwrap()).len(), 1);
        }
        assert!(list(&journal, "copy/.git").is_err());
    }

    #[test]
    fn a_folder_lists_folders_first_without_git_and_says_what_is_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        for folder in [".git", "node_modules/pkg", "src", "Docs", "build"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        for file in [
            "b.ts",
            "A.md",
            ".env",
            ".gitignore",
            "src/c.ts",
            "src/c.log",
        ] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "node_modules/\n/build\n.env\n").unwrap();
        std::fs::write(root.join("src/.gitignore"), "*.log\n").unwrap();
        let (_data, journal) = journal_with(&root);

        let top = list(&journal, "").unwrap();
        assert_eq!(top.path, "");
        assert!(!top.truncated);
        assert_eq!(
            names(&top),
            [
                ("build", Kind::Dir, true),
                ("Docs", Kind::Dir, false),
                ("node_modules", Kind::Dir, true),
                ("src", Kind::Dir, false),
                (".env", Kind::File, true),
                (".gitignore", Kind::File, false),
                ("A.md", Kind::File, false),
                ("b.ts", Kind::File, false),
            ]
        );

        let src = list(&journal, "src/").unwrap();
        assert_eq!(src.path, "src");
        assert_eq!(src.entries[1].path, "src/c.log");
        assert_eq!(
            names(&src),
            [
                (".gitignore", Kind::File, false),
                ("c.log", Kind::File, true),
                ("c.ts", Kind::File, false),
            ]
        );

        // Everything inside an ignored folder is ignored too.
        let modules = list(&journal, "node_modules").unwrap();
        assert_eq!(names(&modules), [("pkg", Kind::Dir, true)]);

        // An absolute path inside the folder is the same folder.
        let absolute = root.join("src");
        let same = list(&journal, absolute.to_str().unwrap()).unwrap();
        assert_eq!(same.path, "src");
    }

    #[test]
    fn nothing_outside_the_folder_nor_in_git_is_listed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(root.join(".git/refs")).unwrap();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(dir.path().join("outside")).unwrap();
        std::fs::write(root.join("file.txt"), "x").unwrap();
        let (_data, journal) = journal_with(&root);
        let outside = dir.path().join("outside");
        for refused in [
            "..",
            "../outside",
            "src/../..",
            "src/./x",
            "src//x",
            ".git",
            ".GIT/refs",
            "src/.git",
            "/etc",
            outside.to_str().unwrap(),
            "file.txt",
            "none",
        ] {
            assert!(list(&journal, refused).is_err(), "{refused}");
        }
        assert!(list_task_dir(&journal, "desk-other", "").is_err());
    }

    #[test]
    fn the_global_excludes_apply_unless_a_gitignore_says_otherwise() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(&root).unwrap();
        for file in ["a.log", "keep.log", "a.ts"] {
            std::fs::write(root.join(file), "x").unwrap();
        }
        std::fs::write(root.join(".gitignore"), "!keep.log\n").unwrap();
        let (_data, journal) = journal_with(&root);
        let mut global = GitignoreBuilder::new("");
        global.add_line(None, "*.log").unwrap();
        let top = list_with(&journal, "desk-task", "", global.build().unwrap(), false).unwrap();
        assert_eq!(
            names(&top),
            [
                (".gitignore", Kind::File, false),
                ("a.log", Kind::File, true),
                ("a.ts", Kind::File, false),
                ("keep.log", Kind::File, false),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_listed_but_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), root.join("leak")).unwrap();
        // A `.gitignore` that is a link is not read either.
        std::fs::write(dir.path().join("rules"), "*\n").unwrap();
        std::os::unix::fs::symlink(dir.path().join("rules"), root.join(".gitignore")).unwrap();
        let (_data, journal) = journal_with(&root);

        let top = list(&journal, "").unwrap();
        assert_eq!(
            names(&top),
            [
                (".gitignore", Kind::Symlink, false),
                ("leak", Kind::Symlink, false),
                ("up", Kind::Symlink, false),
            ]
        );
        assert!(list(&journal, "up").is_err());
    }

    #[test]
    fn a_folder_past_the_limit_is_cut_and_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(root.join(".git")).unwrap();
        for index in 0..MAX_ENTRIES {
            std::fs::write(root.join(format!("f{index}")), "").unwrap();
        }
        let (_data, journal) = journal_with(&root);
        // Exactly the limit once `.git` is left out: nothing is cut.
        let full = list(&journal, "").unwrap();
        assert_eq!(full.entries.len(), MAX_ENTRIES);
        assert!(!full.truncated);

        std::fs::write(root.join("one-more"), "").unwrap();
        let cut = list(&journal, "").unwrap();
        assert_eq!(cut.entries.len(), MAX_ENTRIES);
        assert!(cut.truncated);
    }
}
