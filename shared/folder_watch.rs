//! What moved in an additional folder while an MCP server ran a call. Compiled into the Kernel
//! (`harness/roots.rs`) and into Orcharness Bash (`daemon/roots.rs`).
//!
//! An MCP server runs outside the sandbox with the user's rights: no host stops its writes, and
//! none can prove whose a change is. So the folder is looked at before and after the call, by the
//! names, sizes and times of its files, never their bytes, and what differs is told as seen
//! during that call: not as the server's, and not as something that can be taken back.

use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;

pub const OBSERVED: &str = "root.observed";
/// Entries looked at in one folder; past it the answer says that it is not whole.
const MOST: usize = 20_000;
const DEPTH: usize = 64;
/// Files one event names.
const LISTED: usize = 100;
/// Folders a package manager or a build fills by the thousand: left out, and said to be.
const MADE_AGAIN: [&str; 6] = [
    "node_modules",
    "target",
    ".venv",
    "__pycache__",
    ".next",
    ".turbo",
];
/// What a commit, a checkout or a setting moves in a repository; its index moves by itself.
const GIT: [&str; 4] = ["HEAD", "config", "packed-refs", "logs/HEAD"];

#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: Option<std::time::SystemTime>,
    place: [i64; 3],
}

impl Stamp {
    fn of(info: &std::fs::Metadata) -> Self {
        #[cfg(unix)]
        let place = {
            use std::os::unix::fs::MetadataExt;
            [info.ino() as i64, info.ctime(), info.ctime_nsec()]
        };
        #[cfg(not(unix))]
        let place = [0; 3];
        Self {
            len: info.len(),
            modified: info.modified().ok(),
            place,
        }
    }
}

/// The files of a folder at one moment.
pub struct Look {
    files: BTreeMap<String, Stamp>,
    partial: bool,
}

pub fn look(root: &Path) -> Look {
    let mut look = Look {
        files: BTreeMap::new(),
        partial: false,
    };
    look.enter(root, "", 0);
    look
}

impl Look {
    fn enter(&mut self, folder: &Path, beneath: &str, depth: usize) {
        let Ok(entries) = std::fs::read_dir(folder) else {
            self.partial = true;
            return;
        };
        for entry in entries.flatten() {
            if self.files.len() >= MOST {
                self.partial = true;
                return;
            }
            let name = entry.file_name();
            let (Some(name), Ok(kind)) = (name.to_str(), entry.file_type()) else {
                self.partial = true;
                continue;
            };
            let path = format!("{beneath}{name}");
            if name == ".git" {
                self.repository(&entry.path(), &path);
            } else if kind.is_dir() {
                match MADE_AGAIN.contains(&name) || depth == DEPTH {
                    true => self.partial = true,
                    false => self.enter(&entry.path(), &format!("{path}/"), depth + 1),
                }
            } else if let Ok(info) = entry.metadata() {
                self.files.insert(path, Stamp::of(&info));
            }
        }
    }

    /// One line for a repository, whatever moved in it.
    fn repository(&mut self, folder: &Path, path: &str) {
        for name in GIT {
            if let Ok(info) = folder.join(name).symlink_metadata() {
                self.files
                    .insert(format!("{path}/{name}"), Stamp::of(&info));
            }
        }
    }

    /// The files made, changed or removed since `before`; `None` when nothing moved.
    fn since(&self, before: &Self) -> Option<Vec<String>> {
        let gone = before.files.keys().filter(|p| !self.files.contains_key(*p));
        let moved = self.files.iter();
        let moved = moved.filter(|(path, stamp)| before.files.get(*path) != Some(*stamp));
        let mut paths: Vec<String> = gone
            .chain(moved.map(|(path, _)| path))
            .map(|path| match path.split_once(".git/") {
                Some((above, _)) => format!("{above}.git"),
                None => path.clone(),
            })
            .collect();
        paths.sort();
        paths.dedup();
        (!paths.is_empty()).then_some(paths)
    }
}

/// The event of a call to `tool` of `server`, from the folder as it was `before`; `None` when
/// nothing moved in it.
pub fn observed(
    root_id: &str,
    root: &Path,
    before: &Look,
    server: &str,
    tool: &str,
) -> Option<serde_json::Value> {
    let after = look(root);
    let files = after.since(before)?;
    Some(json!({
        "rootId": root_id, "server": server, "tool": tool,
        "files": &files[..files.len().min(LISTED)],
        "partial": before.partial || after.partial || files.len() > LISTED,
    }))
}

/// The same, read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    /// The MCP server.
    pub server: String,
    /// Its tool.
    pub tool: String,
    /// Made, changed or removed meanwhile, beneath the folder; `.git` for a repository.
    pub files: Vec<String>,
    /// Not all of it.
    pub partial: bool,
}

impl Observed {
    /// From the fields of an event; `None` when they are not those of one.
    pub fn told(said: &serde_json::Value) -> Option<Self> {
        let files = said["files"].as_array()?.iter();
        Some(Self {
            server: said["server"].as_str()?.to_owned(),
            tool: said["tool"].as_str()?.to_owned(),
            files: files
                .map(|path| path.as_str().map(str::to_owned))
                .collect::<Option<_>>()?,
            partial: said["partial"] == true,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn what_moves_is_named_and_what_does_not_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".git/logs")).unwrap();
        fs::write(root.join(".git/index"), "1").unwrap();
        fs::write(root.join(".git/logs/HEAD"), "1").unwrap();
        for file in ["same", "gone", "src/changed"] {
            fs::write(root.join(file), "1").unwrap();
        }
        let before = look(root);
        assert!(observed("x", root, &before, "s", "t").is_none());
        // Git refreshes its index by itself: that is no change of the repository.
        fs::write(root.join(".git/index"), "22").unwrap();
        assert!(observed("x", root, &before, "s", "t").is_none());
        fs::remove_file(root.join("gone")).unwrap();
        // The same size and the same name: its times tell.
        fs::write(root.join("src/changed"), "2").unwrap();
        fs::write(root.join("made"), "3").unwrap();
        fs::write(root.join(".git/logs/HEAD"), "12").unwrap();
        let said = observed("x", root, &before, "s", "t").unwrap();
        let read = Observed::told(&said).unwrap();
        assert_eq!(read.files, [".git", "gone", "made", "src/changed"]);
        assert!(!read.partial);
        assert_eq!((read.server.as_str(), read.tool.as_str()), ("s", "t"));
    }

    #[test]
    fn a_look_that_is_not_whole_says_so() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("node_modules")).unwrap();
        let before = look(dir.path());
        for at in 0..=LISTED {
            fs::write(dir.path().join(format!("{at}")), "").unwrap();
        }
        let said = observed("x", dir.path(), &before, "s", "t").unwrap();
        let read = Observed::told(&said).unwrap();
        assert_eq!((read.files.len(), read.partial), (LISTED, true));
    }
}
