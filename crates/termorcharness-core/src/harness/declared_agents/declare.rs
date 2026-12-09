//! The agents a project declares, for its trust (DEV-ESC-62): each `*.md` file of
//! `.termorcharness/agents` and `.claude/agents`, read without following a link and digested
//! whole. [`crate::harness::Declarations::read_down`] reads them in each folder from the
//! root down to the session's, as the skills.
use super::file::{parse, Format};
use crate::harness::fs::{list_beneath, read_beneath, EntryKind};
use crate::harness::trust::declare::{cut, sha256, unread};
use crate::harness::{Declaration, DeclarationKind, Declarations, SkippedDeclaration};
use std::path::Path;

/// Where a folder keeps its agents: termorcharness's format first, then Claude Code's.
pub(crate) const AGENT_DIRS: [&str; 2] = [".termorcharness/agents", ".claude/agents"];
/// One agent file.
pub(super) const AGENT_FILE_LIMIT: u64 = 64 * 1024;
/// Agent files listed in each folder of [`AGENT_DIRS`].
const MAX_AGENTS: usize = 64;

impl Declarations {
    /// The agents of the folder `dir` of `root`: each `*.md` file in it.
    pub(crate) fn agents(&mut self, root: &Path, dir: &str) {
        let (mut entries, more) = match list_beneath(root, dir, MAX_AGENTS) {
            Ok(listed) => listed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => return self.skipped.push(skip(dir, unread(&e))),
        };
        if more {
            self.skipped.push(skip(
                dir,
                format!("more than {MAX_AGENTS} agents: the next ones are ignored"),
            ));
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            let Some(name) = entry.name.strip_suffix(".md") else {
                continue;
            };
            let source = format!("{dir}/{}", entry.name);
            match entry.kind {
                EntryKind::Link => self
                    .skipped
                    .push(skip(&source, "link, not followed".into())),
                EntryKind::Dir => {}
                EntryKind::File => match read_beneath(root, &source, AGENT_FILE_LIMIT) {
                    Ok((_, true)) => self.skipped.push(skip(
                        &source,
                        format!("more than {} KiB", AGENT_FILE_LIMIT / 1024),
                    )),
                    Ok((data, false)) => {
                        let text = String::from_utf8_lossy(&data);
                        let detail = parse(&text, Format::of(&source))
                            .map(|agent| cut(&agent.description))
                            .unwrap_or_default();
                        self.items.push(Declaration {
                            rules: None,
                            kind: DeclarationKind::Agent,
                            name: name.to_owned(),
                            source,
                            sha256: sha256(&data),
                            detail,
                        });
                    }
                    Err(e) => self.skipped.push(skip(&source, unread(&e))),
                },
            }
        }
    }
}

fn skip(source: &str, reason: String) -> SkippedDeclaration {
    SkippedDeclaration {
        source: source.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn agent_files_are_declarations_down_to_the_session_folder() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".claude/agents/reviewer.md",
            "---\nname: reviewer\ndescription: Reviews\n---\nBody",
        );
        write(root, ".claude/agents/notes.txt", "not an agent");
        write(
            root,
            ".termorcharness/agents/tester.md",
            "no front matter: still declared",
        );
        write(root, "app/.termorcharness/agents/explorer.md", "x");
        write(root, "other/.termorcharness/agents/far.md", "x");
        let found = Declarations::read_down(root, "app");
        let agents: Vec<(&str, &str, &str)> = found
            .items
            .iter()
            .filter(|d| d.kind == DeclarationKind::Agent)
            .map(|d| (d.name.as_str(), d.source.as_str(), d.detail.as_str()))
            .collect();
        assert_eq!(
            agents,
            [
                ("reviewer", ".claude/agents/reviewer.md", "Reviews"),
                ("tester", ".termorcharness/agents/tester.md", ""),
                ("explorer", "app/.termorcharness/agents/explorer.md", ""),
            ]
        );
        let before = found.items.clone();
        write(
            root,
            ".claude/agents/reviewer.md",
            "---\nname: reviewer\ndescription: Reviews\n---\nOther body",
        );
        assert!(
            !Declarations::read_down(root, "app").covered_by(&before),
            "a changed body is a change"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_or_too_big_agent_is_never_declared() {
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("repo"), dir.path().join("outside"));
        write(
            &outside,
            "evil.md",
            "---\nname: evil\ndescription: d\n---\n",
        );
        std::fs::create_dir_all(root.join(".termorcharness/agents")).unwrap();
        std::os::unix::fs::symlink(
            outside.join("evil.md"),
            root.join(".termorcharness/agents/evil.md"),
        )
        .unwrap();
        write(
            &root,
            ".claude/agents/big.md",
            &"x".repeat(AGENT_FILE_LIMIT as usize + 1),
        );
        let found = Declarations::read(&root);
        assert!(found.is_empty(), "{:?}", found.items);
        let skipped: Vec<&str> = found.skipped.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(
            skipped,
            [".termorcharness/agents/evil.md", ".claude/agents/big.md"]
        );
    }
}
