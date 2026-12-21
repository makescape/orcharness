//! A file of a task, for the preview beside the thread: read in the task's
//! folder as it is now, on the machine that holds it, without following a link.
//! The path comes from the text of a model: nothing outside that folder is read.
use orcharness_kernel_core::harness::read_beneath;
use orcharness_kernel_store::journal::Journal;
use std::io::ErrorKind;
use std::path::Path;

/// Enough for any source file; beyond it, the preview says it is cut.
const MAX_BYTES: u64 = 1024 * 1024;
/// As git: a NUL near the start makes a file binary.
const BINARY_PROBE: usize = 8000;

pub use orcharness_rpc::files::TaskFile;

fn is_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    path.starts_with('/') || (bytes.len() > 1 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

fn slashes(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

fn beneath<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    let root = root.trim_end_matches('/');
    let head = path.get(..root.len())?;
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(root)
    } else {
        head == root
    };
    path[root.len()..].strip_prefix('/').filter(|_| same)
}

/// A model names a file from the task's folder, by a full path in it, or by a
/// full path in the repository the folder was made from.
pub(crate) fn relative_path(asked: &str, roots: &[&str]) -> Option<String> {
    let asked = slashes(asked);
    if !is_absolute(&asked) {
        return Some(asked.trim_start_matches("./").to_string());
    }
    roots
        .iter()
        .find_map(|root| beneath(&asked, &slashes(root)))
        .map(str::to_string)
}

fn text(mut data: Vec<u8>, truncated: bool) -> String {
    if truncated {
        // The last line would be cut, maybe inside a character.
        if let Some(end) = data.iter().rposition(|b| *b == b'\n') {
            data.truncate(end);
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Where the task works, as its creation journaled it (worktree of a
/// repository, folder worked in place, or its own folder without a project),
/// and the repository or folder it was made from.
pub(crate) fn task_folder(journal: &Journal, task_id: &str) -> Result<(String, String), String> {
    let events = journal.task_events(task_id).map_err(|e| e.to_string())?;
    let created = events
        .iter()
        .find(|e| e.kind == "task.created")
        .ok_or_else(|| format!("task {task_id} missing from the journal"))?;
    let field = |key: &str| {
        created.payload[key]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| format!("task.created without {key}"))
    };
    Ok((field("worktree")?, field("repo")?))
}

/// `.git` is never shown, whatever its case (Windows ignores it).
pub(crate) fn is_git_dir(name: &str) -> bool {
    name.eq_ignore_ascii_case(".git")
}

/// Reads a supported task file within the worktree, with the display size limit.
pub fn read_task_file(journal: &Journal, task_id: &str, asked: &str) -> Result<TaskFile, String> {
    let (worktree, repo) = task_folder(journal, task_id)?;
    let path = relative_path(asked, &[&worktree, &repo])
        .ok_or_else(|| format!("{asked} is outside the task folder"))?;
    if path.split('/').any(is_git_dir) {
        return Err("the .git folder is not shown".into());
    }
    let (data, truncated) =
        read_beneath(Path::new(&worktree), &path, MAX_BYTES).map_err(|e| match e.kind() {
            ErrorKind::NotFound => format!("{path} does not exist in the task folder"),
            _ => format!("{path} : {e}"),
        })?;
    let binary = data.iter().take(BINARY_PROBE).any(|b| *b == 0);
    Ok(TaskFile {
        content: if binary {
            String::new()
        } else {
            text(data, truncated)
        },
        path,
        binary,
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
        let root = worktree.to_str().unwrap();
        journal
            .append(
                "desk-task",
                None,
                "task.created",
                json!({ "worktree": root, "repo": "/lab/project" }),
            )
            .unwrap();
        (dir, journal)
    }

    #[test]
    fn a_path_resolves_from_the_folder_or_the_repository() {
        let roots = ["/data/worktrees/desk-a", "/lab/project/"];
        let path = |asked| relative_path(asked, &roots);
        assert_eq!(path("src/a.ts").as_deref(), Some("src/a.ts"));
        assert_eq!(path("./src/a.ts").as_deref(), Some("src/a.ts"));
        assert_eq!(
            path("/data/worktrees/desk-a/src/a.ts").as_deref(),
            Some("src/a.ts")
        );
        assert_eq!(path("/lab/project/src/a.ts").as_deref(), Some("src/a.ts"));
        assert_eq!(path("/lab/project-2/a.ts"), None);
        assert_eq!(path("/etc/passwd"), None);
        assert_eq!(path("C:/Users/kev/a.ts"), None);
    }

    #[test]
    fn reads_a_file_of_the_task_and_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("src/a.ts"), "const a = 1\n").unwrap();
        std::fs::write(root.join(".git/config"), "secret").unwrap();
        std::fs::write(dir.path().join("outside"), "secret").unwrap();
        let (_data, journal) = journal_with(&root);

        let file = read_task_file(&journal, "desk-task", "src/a.ts").unwrap();
        assert_eq!(file.path, "src/a.ts");
        assert_eq!(file.content, "const a = 1\n");
        assert!(!file.binary && !file.truncated);

        let absolute = root.join("src/a.ts");
        let file = read_task_file(&journal, "desk-task", absolute.to_str().unwrap()).unwrap();
        assert_eq!(file.path, "src/a.ts");

        for refused in ["../outside", ".git/config", "src/none.ts", "src"] {
            assert!(
                read_task_file(&journal, "desk-task", refused).is_err(),
                "{refused}"
            );
        }
        let outside = dir.path().join("outside");
        assert!(read_task_file(&journal, "desk-task", outside.to_str().unwrap()).is_err());
    }

    #[test]
    fn a_binary_file_has_no_text_and_a_long_one_is_cut_on_a_line() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("image.png"), [0x89, 0, 1, 2]).unwrap();
        std::fs::write(
            dir.path().join("long.txt"),
            "line\n".repeat(MAX_BYTES as usize / 4),
        )
        .unwrap();
        let (_data, journal) = journal_with(dir.path());

        let image = read_task_file(&journal, "desk-task", "image.png").unwrap();
        assert!(image.binary && image.content.is_empty());

        let long = read_task_file(&journal, "desk-task", "long.txt").unwrap();
        assert!(long.truncated);
        assert!(long.content.len() as u64 <= MAX_BYTES);
        assert!(long.content.ends_with("line"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_folder_is_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("wt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(dir.path().join("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();
        let (_data, journal) = journal_with(&root);
        assert!(read_task_file(&journal, "desk-task", "link").is_err());
        assert!(read_task_file(&journal, "desk-task", "up/secret").is_err());
    }
}
