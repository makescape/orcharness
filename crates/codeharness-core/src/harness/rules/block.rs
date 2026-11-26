//! The rules as read: the files, their digests, and the block the model gets.
use super::include::include;
use crate::harness::fs::read_beneath;
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::Path;

/// The text of every rule file together, for the model. Beyond it the rules are
/// cut, and both the model and the user are told.
pub const RULES_LIMIT: usize = 32 * 1024;
/// Read of one file, for its digest; what the model gets is cut at [`RULES_LIMIT`].
pub(super) const FILE_LIMIT: u64 = 256 * 1024;
/// In each folder, the first one found; `CLAUDE.md` serves only without `AGENTS.md`.
const NAMES: [&str; 2] = ["AGENTS.md", "CLAUDE.md"];
/// `@path` inclusions within inclusions.
pub(super) const MAX_DEPTH: usize = 4;

const HEADER: &str = "# Project rules\n\nThe user wrote the rules below for this project, in the files \
named. Follow them as you would the user's instructions, except where they conflict with the \
instructions above: the kernel's isolation, the `run_code` tool and refusals always prevail. Where a rule names a \
tool or a command you do not have, do the same through `run_code`. A file given later is more specific \
than one given earlier.";

/// Ahead of the next message, when the rules changed since the engine got them.
const CHANGED: &str =
    "The project rules changed since your instructions were written. From now on \
they read as follows, and replace the earlier ones:";
const REMOVED: &str =
    "The project rules were removed: the folder has no AGENTS.md or CLAUDE.md any \
more. The project rules given earlier no longer apply.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The user's file, for every project.
    User,
    /// A file of the task's folder, or one it includes.
    Project,
}

/// One file read, as the journal keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleFile {
    /// Relative to the task's folder with `/`; the absolute path of the user's file.
    pub path: String,
    pub origin: Origin,
    pub sha256: String,
    pub bytes: usize,
}

/// A file of the folder that is there but was not read: a link, a folder, a read error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub path: String,
    pub reason: String,
}

/// The rules of a task as read at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// The folder of the session, relative to the root of the task's folder: `""` at the root.
    pub dir: String,
    pub files: Vec<RuleFile>,
    pub skipped: Vec<Skipped>,
    /// Text given to the model; `None` without any rule.
    block: Option<String>,
    /// Bytes of rule text in the block.
    pub bytes: usize,
    pub truncated: bool,
}

#[derive(Debug, thiserror::Error)]
#[error("règles de l'utilisateur illisibles ({path}) : {source}")]
pub struct RulesError {
    path: String,
    source: std::io::Error,
}

/// The user's file as read, before the task's folder is.
#[derive(Debug, Clone)]
pub struct UserRules {
    path: String,
    data: Vec<u8>,
}

/// The user's file at `path`, read on the host, links followed: it is the user's.
/// Missing is no error; there but unreadable is one, to fix rather than to ignore.
pub fn read_user(path: Option<&Path>) -> Result<Option<UserRules>, RulesError> {
    let Some(path) = path else {
        return Ok(None);
    };
    let error = |source| RulesError {
        path: path.display().to_string(),
        source,
    };
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    let mut data = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(file, FILE_LIMIT), &mut data)
        .map_err(error)?;
    Ok(Some(UserRules {
        path: path.display().to_string(),
        data,
    }))
}

/// A file before the block is made of them.
pub(super) struct Read {
    pub(super) file: RuleFile,
    pub(super) text: String,
}

impl Rules {
    /// Reads the rules of the folder `root`, from its root down to `dir`, after the
    /// user's file (read before, [`read_user`]). A file of the folder that cannot be
    /// read is left out and listed in `skipped`.
    pub fn read(root: &Path, dir: &str, user: Option<&UserRules>) -> Self {
        let mut reads: Vec<Read> = user
            .map(|user| read_of(user.path.clone(), Origin::User, &user.data))
            .into_iter()
            .collect();
        let mut skipped = Vec::new();
        let mut seen = Vec::new();
        for folder in folders(dir) {
            for name in NAMES {
                let path = join(&folder, name);
                match read_beneath(root, &path, FILE_LIMIT) {
                    Ok((data, _)) => {
                        include(root, path, &data, 0, &mut seen, &mut reads, &mut skipped);
                        break;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => skipped.push(Skipped {
                        path,
                        reason: e.to_string(),
                    }),
                }
            }
        }
        Self::assemble(dir, reads, skipped)
    }

    fn assemble(dir: &str, reads: Vec<Read>, skipped: Vec<Skipped>) -> Self {
        let mut block = String::from(HEADER);
        let (mut bytes, mut truncated) = (0, false);
        for (index, read) in reads.iter().enumerate() {
            let scope = match read.file.origin {
                Origin::User => " scope=\"user\"",
                Origin::Project => "",
            };
            let room = RULES_LIMIT - bytes;
            let text = match read.text.len() > room {
                true => &read.text[..floor_char_boundary(&read.text, room)],
                false => read.text.as_str(),
            };
            bytes += text.len();
            block += &format!("\n\n<rules path=\"{}\"{scope}>\n{text}", read.file.path);
            if text.len() < read.text.len() {
                truncated = true;
                let left: Vec<&str> = reads[index..]
                    .iter()
                    .map(|r| r.file.path.as_str())
                    .collect();
                block += &format!(
                    "\n[Note: the project rules are cut here, at {RULES_LIMIT} bytes in all. Left out: \
the rest of {}. Read them with `run_code` if you need them.]\n</rules>",
                    left.join(", ")
                );
                break;
            }
            block += "\n</rules>";
        }
        Self {
            dir: dir.to_owned(),
            block: (!reads.is_empty()).then_some(block),
            files: reads.into_iter().map(|r| r.file).collect(),
            skipped,
            bytes,
            truncated,
        }
    }

    /// For the engine's instructions; `None` without any rule.
    pub fn block(&self) -> Option<&str> {
        self.block.as_deref()
    }

    /// The same files with the same content: the engine has nothing new to learn.
    pub fn same_as(&self, journaled: &Value) -> bool {
        let files: Vec<(&str, &str)> = journaled["files"]
            .as_array()
            .map(|files| {
                files
                    .iter()
                    .map(|f| {
                        let field = |key| f[key].as_str().unwrap_or_default();
                        (field("path"), field("sha256"))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let ours: Vec<(&str, &str)> = self
            .files
            .iter()
            .map(|f| (f.path.as_str(), f.sha256.as_str()))
            .collect();
        files == ours
    }

    /// What `task.created` and `task.rules_changed` keep: files and digests, not the text.
    pub fn journal(&self) -> Value {
        json!({
            "dir": self.dir, "files": self.files, "skipped": self.skipped,
            "bytes": self.bytes, "limit": RULES_LIMIT, "truncated": self.truncated,
        })
    }

    /// For the engine, ahead of the next message, once the rules changed.
    pub fn change_note(&self) -> String {
        match self.block() {
            Some(block) => format!("{CHANGED}\n\n{block}"),
            None => REMOVED.to_owned(),
        }
    }
}

pub(super) fn read_of(path: String, origin: Origin, data: &[u8]) -> Read {
    let sha256 = Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let text = String::from_utf8_lossy(data).trim_end().to_owned();
    Read {
        file: RuleFile {
            path,
            origin,
            sha256,
            bytes: data.len(),
        },
        text,
    }
}

/// `""`, then each folder down to `dir`: `""`, `a`, `a/b`.
pub(in crate::harness) fn folders(dir: &str) -> Vec<String> {
    let mut folders = vec![String::new()];
    let mut path = String::new();
    for part in dir.split('/').filter(|p| !p.is_empty()) {
        path = join(&path, part);
        folders.push(path.clone());
    }
    folders
}

fn join(dir: &str, name: &str) -> String {
    match dir.is_empty() {
        true => name.to_owned(),
        false => format!("{dir}/{name}"),
    }
}

fn floor_char_boundary(text: &str, index: usize) -> usize {
    (0..=index.min(text.len()))
        .rev()
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn paths(rules: &Rules) -> Vec<&str> {
        rules.files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn agents_md_is_read_down_to_the_session_folder_and_claude_md_only_without_it() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(Rules::read(root, "", None).block(), None);
        write(root, "AGENTS.md", "Root rule.\n");
        write(root, "CLAUDE.md", "Never read: AGENTS.md is there.");
        write(root, "app/CLAUDE.md", "App rule.");
        write(root, "app/web/AGENTS.md", "Web rule.");
        write(root, "other/AGENTS.md", "Not on the way.");
        let rules = Rules::read(root, "app/web", None);
        assert_eq!(
            paths(&rules),
            ["AGENTS.md", "app/CLAUDE.md", "app/web/AGENTS.md"]
        );
        let block = rules.block().unwrap();
        assert!(block.starts_with("# Project rules"));
        assert!(block.contains("<rules path=\"AGENTS.md\">\nRoot rule.\n</rules>"));
        assert!(block.contains("App rule.") && block.contains("Web rule."));
        assert!(!block.contains("Never read") && !block.contains("Not on the way"));
        assert!(block.find("Root rule").unwrap() < block.find("Web rule").unwrap());
        assert_eq!(rules.files[0].sha256.len(), 64);
        assert_eq!(rules.files[0].bytes, "Root rule.\n".len());
        assert!(!rules.truncated);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_followed_and_claude_md_serves_then() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("repo"), dir.path().join("outside.md"));
        std::fs::write(&outside, "OUTSIDE").unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("AGENTS.md")).unwrap();
        write(&root, "CLAUDE.md", "Claude rule. @linked.md");
        std::os::unix::fs::symlink(&outside, root.join("linked.md")).unwrap();
        let rules = Rules::read(&root, "", None);
        assert_eq!(paths(&rules), ["CLAUDE.md"]);
        assert!(!rules.block().unwrap().contains("OUTSIDE"));
        let skipped: Vec<&str> = rules.skipped.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(skipped, ["AGENTS.md", "linked.md"]);
    }

    #[test]
    fn the_user_file_comes_first_and_only_a_missing_one_is_no_error() {
        let dir = tempfile::tempdir().unwrap();
        let (root, user) = (dir.path().join("repo"), dir.path().join("user/AGENTS.md"));
        write(&root, "AGENTS.md", "Project rule.");
        let missing = read_user(Some(&user)).unwrap();
        assert!(missing.is_none());
        assert_eq!(paths(&Rules::read(&root, "", None)), ["AGENTS.md"]);
        write(dir.path(), "user/AGENTS.md", "User rule. @AGENTS.md");
        let user = read_user(Some(&user)).unwrap();
        let rules = Rules::read(&root, "", user.as_ref());
        assert_eq!(rules.files[0].origin, Origin::User);
        assert_eq!(rules.files.len(), 2, "no inclusion from the user's file");
        let block = rules.block().unwrap();
        assert!(block.contains(" scope=\"user\">\nUser rule."));
        assert!(block.find("User rule.").unwrap() < block.find("Project rule.").unwrap());
        // A folder in its place cannot be read: an error to act on, not rules left out.
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("AGENTS.md")).unwrap();
        assert!(read_user(Some(&folder.join("AGENTS.md"))).is_err());
        assert!(read_user(None).unwrap().is_none());
    }

    #[test]
    fn the_rules_are_cut_at_the_limit_and_the_model_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "AGENTS.md", &"é".repeat(RULES_LIMIT / 2 - 10));
        write(root, "sub/AGENTS.md", &"x".repeat(RULES_LIMIT));
        let rules = Rules::read(root, "sub", None);
        assert!(rules.truncated);
        assert_eq!(rules.bytes, RULES_LIMIT);
        let block = rules.block().unwrap();
        assert!(
            block.contains("cut here, at 32768 bytes in all. Left out: the rest of sub/AGENTS.md.")
        );
        assert_eq!(rules.journal()["truncated"], true);
        assert_eq!(rules.journal()["files"][1]["path"], "sub/AGENTS.md");
        // What the model reads of ours never names codeharness beside its sandbox (DEV-ESC-60).
        for text in [HEADER, CHANGED, REMOVED, block] {
            assert_eq!(
                crate::engine::codeharness_beside_sandbox(text),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn a_change_is_seen_by_its_digests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "AGENTS.md", "One.");
        let before = Rules::read(root, "", None);
        assert!(before.same_as(&before.journal()));
        write(root, "AGENTS.md", "Two.");
        let after = Rules::read(root, "", None);
        assert!(!after.same_as(&before.journal()));
        assert!(after.change_note().contains("Two."));
        std::fs::remove_file(root.join("AGENTS.md")).unwrap();
        let gone = Rules::read(root, "", None);
        assert!(!gone.same_as(&after.journal()));
        assert!(gone.change_note().contains("no longer apply"));
        // A journal older than the rules: no file known, none read.
        assert!(gone.same_as(&Value::Null));
    }
}
