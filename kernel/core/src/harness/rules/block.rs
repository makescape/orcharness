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
/// The rule files of a folder. Each engine reads the ones it reads natively: Claude
/// Code `CLAUDE.md` then `CLAUDE.local.md`, Codex `AGENTS.override.md` in place of
/// `AGENTS.md`, the others `AGENTS.md`; `AGENTS.md` or `CLAUDE.md` alone serves all.
const NAMES: [&str; 4] = [
    "AGENTS.md",
    "AGENTS.override.md",
    "CLAUDE.md",
    "CLAUDE.local.md",
];
/// `@path` inclusions within inclusions.
pub(super) const MAX_DEPTH: usize = 4;

const HEADER: &str = "# Project rules\n\nThe user wrote the rules below for this project, in the files \
named. Follow them as you would the user's instructions, except where they conflict with the \
instructions above: the kernel's isolation, the `run_code` tool and refusals always prevail. A rule against working around a permission refusal \
does not forbid asking the operator through a route the instructions above offer (such as \
`orcharness.host_command`); a rule that forbids a command or host commands still holds. Where a rule names a \
tool or a command you do not have, do the same through `run_code`. A file given later is more specific \
than one given earlier.";

/// Ahead of the next message, when the rules changed since the engine got them.
const CHANGED: &str =
    "The project rules changed since your instructions were written. From now on \
they read as follows, and replace the earlier ones:";
const REMOVED: &str =
    "The project rules were removed: the folder has no AGENTS.md or CLAUDE.md any \
more. The project rules given earlier no longer apply.";

/// Source of a loaded rule file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The user's file, for every project.
    User,
    /// A file of the task's folder, or one it includes.
    Project,
}

/// The engine a block of rules is for: through orcharness, each gets the files it
/// would read natively ([`Audience`]).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RulesFor {
    /// Rule audience for a Claude Code engine.
    Claude,
    /// Rule audience for a Codex engine.
    Codex,
    /// Common project rules for engines without a provider-specific file.
    #[default]
    Other,
}

impl RulesFor {
    pub(super) const ALL: [RulesFor; 3] = [RulesFor::Claude, RulesFor::Codex, RulesFor::Other];

    /// From an engine's id in the registry: `claude`, `codex`, an ACP agent's.
    pub fn of(engine: &str) -> Self {
        match engine {
            "claude" => RulesFor::Claude,
            "codex" => RulesFor::Codex,
            _ => RulesFor::Other,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// The engines a rule file reaches.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// Offer this file regardless of engine audience.
    #[default]
    All,
    /// A file only Claude Code reads natively: the user's `CLAUDE.md`, or a project
    /// `CLAUDE.md` beside an `AGENTS.md`.
    Claude,
    /// A file only Codex reads natively: the user's `AGENTS.md` of Codex, or a
    /// project `AGENTS.override.md`.
    Codex,
    /// A project `AGENTS.md` beside a `CLAUDE.md`.
    NotClaude,
    /// A project `AGENTS.md` beside an `AGENTS.override.md`, or orcharness's user
    /// file when Codex has its own.
    NotCodex,
    /// Neither Claude Code nor Codex: each has its own file instead.
    Other,
}

impl Audience {
    pub(super) fn reaches(self, engine: RulesFor) -> bool {
        match self {
            Audience::All => true,
            Audience::Claude => engine == RulesFor::Claude,
            Audience::Codex => engine == RulesFor::Codex,
            Audience::NotClaude => engine != RulesFor::Claude,
            Audience::NotCodex => engine != RulesFor::Codex,
            Audience::Other => engine == RulesFor::Other,
        }
    }

    /// The other engines, and Claude Code and Codex when `claude` and `codex` say so.
    pub fn others_and(claude: bool, codex: bool) -> Self {
        match (claude, codex) {
            (true, true) => Audience::All,
            (false, true) => Audience::NotClaude,
            (true, false) => Audience::NotCodex,
            (false, false) => Audience::Other,
        }
    }

    fn is_all(&self) -> bool {
        *self == Audience::All
    }
}

/// One file read, as the journal keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuleFile {
    /// Relative to the task's folder with `/`; the absolute path of the user's file.
    pub path: String,
    /// Whether the rules came from project or user settings.
    pub origin: Origin,
    /// SHA-256 digest of the bytes read from the file.
    pub sha256: String,
    /// Size of the rule text read from the file, in bytes.
    pub bytes: usize,
    /// Absent: every engine.
    #[serde(rename = "for", skip_serializing_if = "Audience::is_all")]
    pub audience: Audience,
}

/// A file of the folder that is there but was not read: a link, a folder, a read error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Skipped {
    /// Path of the rule file that could not be loaded.
    pub path: String,
    /// Reason the entry was excluded from the task instructions.
    pub reason: String,
}

/// The rules of a task as read at one moment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
    /// The folder of the session, relative to the root of the task's folder: `""` at the root.
    pub dir: String,
    /// Files that supplied instructions to at least one audience.
    pub files: Vec<RuleFile>,
    /// Located rule files the harness could not use.
    pub skipped: Vec<Skipped>,
    /// Text given to each engine ([`RulesFor`]); `None` without any rule for it.
    blocks: [Option<String>; 3],
    /// Bytes of rule text in the largest block.
    pub bytes: usize,
    /// Whether a block was cut.
    pub truncated: bool,
    /// The user's files that do not read, and the engines they are for.
    unread: Vec<(Audience, String)>,
}

/// A configured user rules file could not be read.
#[derive(Debug, thiserror::Error)]
#[error("unreadable user rules ({path}): {source}")]
pub struct RulesError {
    path: String,
    source: std::io::Error,
}

/// The user's file as read, before the task's folder is.
#[derive(Debug, Clone)]
pub struct UserRules {
    path: String,
    data: Vec<u8>,
    audience: Audience,
    /// Why it does not read, for engines other than the one it was read for: theirs
    /// say it rather than take another file in its place ([`Rules::check`]).
    unread: Option<String>,
}

impl UserRules {
    /// For the engines of `audience` only: the file an agent reads natively.
    pub fn for_engines(mut self, audience: Audience) -> Self {
        self.audience = audience;
        self
    }

    pub(super) fn audience(&self) -> Audience {
        self.audience
    }

    /// A file of `audience` that does not read, kept as `error`.
    pub(super) fn unread(error: &RulesError, audience: Audience) -> Self {
        Self {
            path: error.path.clone(),
            data: Vec::new(),
            audience,
            unread: Some(error.to_string()),
        }
    }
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
        audience: Audience::All,
        unread: None,
    }))
}

/// A file before the block is made of them.
pub(super) struct Read {
    pub(super) file: RuleFile,
    pub(super) text: String,
}

impl Rules {
    /// Reads the rules of the folder `root`, from its root down to `dir`, after the
    /// user's files (read before, [`read_user`]). A file of the folder that cannot be
    /// read is left out and listed in `skipped`.
    pub fn read(root: &Path, dir: &str, users: &[UserRules]) -> Self {
        let unread: Vec<(Audience, String)> = users
            .iter()
            .filter_map(|user| Some((user.audience, user.unread.clone()?)))
            .collect();
        let mut reads: Vec<Read> = users
            .iter()
            .filter(|user| user.unread.is_none())
            .map(|user| {
                let mut read = read_of(user.path.clone(), Origin::User, &user.data);
                read.file.audience = user.audience;
                read
            })
            .collect();
        let mut skipped = Vec::new();
        let mut seen = Vec::new();
        for folder in folders(dir) {
            let mut found = Vec::new();
            for name in NAMES {
                let path = join(&folder, name);
                match read_beneath(root, &path, FILE_LIMIT) {
                    Ok((data, _)) => found.push((name, path, data)),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => skipped.push(Skipped {
                        path,
                        reason: e.to_string(),
                    }),
                }
            }
            let has = |wanted: &str| found.iter().any(|(name, _, _)| *name == wanted);
            // Claude Code reads no AGENTS.md beside a CLAUDE.md or a CLAUDE.local.md
            // (its default `claude-md-or-agents-md`).
            let (agents, claude, codex) = (
                has("AGENTS.md"),
                has("CLAUDE.md") || has("CLAUDE.local.md"),
                has("AGENTS.override.md"),
            );
            for (name, path, data) in found {
                let audience = match name {
                    "AGENTS.override.md" => Audience::Codex,
                    "CLAUDE.local.md" => Audience::Claude,
                    "CLAUDE.md" if agents => Audience::Claude,
                    "CLAUDE.md" => Audience::others_and(true, !codex),
                    _ => Audience::others_and(!claude, !codex),
                };
                let at = (root, audience);
                include(at, path, &data, 0, &mut seen, &mut reads, &mut skipped);
            }
        }
        Self {
            unread,
            ..Self::assemble(dir, reads, skipped)
        }
    }

    /// Whether `engine` may have its rules: not when a user's file it reads does not
    /// read, whose error it then gets (a sub-agent on another engine than the turn's).
    pub fn check(&self, engine: RulesFor) -> Result<(), String> {
        match self
            .unread
            .iter()
            .find(|(audience, _)| audience.reaches(engine))
        {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    fn assemble(dir: &str, reads: Vec<Read>, skipped: Vec<Skipped>) -> Self {
        let (mut bytes, mut truncated) = (0, false);
        let blocks = RulesFor::ALL.map(|engine| {
            // A file two of its folder's files include comes once.
            let mut paths = Vec::new();
            let mine: Vec<&Read> = reads
                .iter()
                .filter(|r| r.file.audience.reaches(engine))
                .filter(|r| {
                    let new = !paths.contains(&r.file.path);
                    paths.push(r.file.path.clone());
                    new
                })
                .collect();
            let (block, size, cut) = Self::block_of(&mine)?;
            bytes = bytes.max(size);
            truncated |= cut;
            Some(block)
        });
        Self {
            dir: dir.to_owned(),
            blocks,
            files: reads.into_iter().map(|r| r.file).collect(),
            skipped,
            bytes,
            truncated,
            unread: Vec::new(),
        }
    }

    /// The block of `reads`, its bytes of rule text and whether it was cut.
    fn block_of(reads: &[&Read]) -> Option<(String, usize, bool)> {
        if reads.is_empty() {
            return None;
        }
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
        Some((block, bytes, truncated))
    }

    /// For the instructions of `engine`; `None` without any rule for it.
    pub fn block(&self, engine: RulesFor) -> Option<&str> {
        self.blocks[engine.index()].as_deref()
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

    /// For `engine`, ahead of the next message, once the rules changed.
    pub fn change_note(&self, engine: RulesFor) -> String {
        match self.block(engine) {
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
            audience: Audience::All,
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
    fn each_engine_reads_down_to_the_session_folder_the_file_it_reads_natively() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert_eq!(Rules::read(root, "", &[]).block(RulesFor::Codex), None);
        write(root, "AGENTS.md", "Root rule.\n");
        write(root, "CLAUDE.md", "Claude root rule.");
        write(root, "app/CLAUDE.md", "App rule.");
        write(root, "app/web/AGENTS.md", "Web rule.");
        write(root, "other/AGENTS.md", "Not on the way.");
        let rules = Rules::read(root, "app/web", &[]);
        assert_eq!(
            paths(&rules),
            [
                "AGENTS.md",
                "CLAUDE.md",
                "app/CLAUDE.md",
                "app/web/AGENTS.md"
            ]
        );
        assert_eq!(rules.journal()["files"][0]["for"], "not_claude");
        assert_eq!(rules.journal()["files"][1]["for"], "claude");
        assert!(rules.journal()["files"][2].get("for").is_none());
        let block = rules.block(RulesFor::Codex).unwrap();
        assert!(block.starts_with("# Project rules"));
        assert!(block.contains("<rules path=\"AGENTS.md\">\nRoot rule.\n</rules>"));
        assert!(block.contains("App rule.") && block.contains("Web rule."));
        assert!(!block.contains("Claude root rule") && !block.contains("Not on the way"));
        assert_eq!(rules.block(RulesFor::Other), Some(block));
        // Claude Code reads CLAUDE.md where both are; a file alone serves every engine.
        let claude = rules.block(RulesFor::Claude).unwrap();
        assert!(claude.contains("Claude root rule.") && !claude.contains("Root rule.\n"));
        assert!(claude.contains("App rule.") && claude.contains("Web rule."));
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
        let rules = Rules::read(&root, "", &[]);
        assert_eq!(paths(&rules), ["CLAUDE.md"]);
        assert!(!rules.block(RulesFor::Codex).unwrap().contains("OUTSIDE"));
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
        assert_eq!(paths(&Rules::read(&root, "", &[])), ["AGENTS.md"]);
        write(dir.path(), "user/AGENTS.md", "User rule. @AGENTS.md");
        let user: Vec<UserRules> = read_user(Some(&user)).unwrap().into_iter().collect();
        let rules = Rules::read(&root, "", &user);
        assert_eq!(rules.files[0].origin, Origin::User);
        assert_eq!(rules.files.len(), 2, "no inclusion from the user's file");
        let block = rules.block(RulesFor::Codex).unwrap();
        assert!(block.contains(" scope=\"user\">\nUser rule."));
        assert!(block.find("User rule.").unwrap() < block.find("Project rule.").unwrap());
        // A folder in its place cannot be read: an error to act on, not rules left out.
        let folder = dir.path().join("folder");
        std::fs::create_dir_all(folder.join("AGENTS.md")).unwrap();
        assert!(read_user(Some(&folder.join("AGENTS.md"))).is_err());
        assert!(read_user(None).unwrap().is_none());
    }

    #[test]
    fn an_agent_s_own_user_file_reaches_that_engine_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        write(&root, "AGENTS.md", "Project rule.");
        write(dir.path(), "common/AGENTS.md", "Common rule.");
        write(dir.path(), "claude/CLAUDE.md", "Claude user rule.");
        write(dir.path(), "codex/AGENTS.md", "Codex user rule.");
        let read = |path: &str, audience| {
            read_user(Some(&dir.path().join(path)))
                .unwrap()
                .unwrap()
                .for_engines(audience)
        };
        let users = [
            read("common/AGENTS.md", Audience::All),
            read("claude/CLAUDE.md", Audience::Claude),
            read("codex/AGENTS.md", Audience::Codex),
        ];
        let rules = Rules::read(&root, "", &users);
        let block = |engine| rules.block(engine).unwrap().to_owned();
        let (claude, codex, other) = (
            block(RulesFor::Claude),
            block(RulesFor::Codex),
            block(RulesFor::Other),
        );
        assert!(claude.contains("Claude user rule.") && !claude.contains("Codex user rule."));
        assert!(codex.contains("Codex user rule.") && !codex.contains("Claude user rule."));
        assert!(!other.contains("Claude user rule.") && !other.contains("Codex user rule."));
        for block in [&claude, &codex, &other] {
            let common = block.find("Common rule.").unwrap();
            assert!(common < block.find("Project rule.").unwrap());
        }
        // Common, then the agent's own, then the project's.
        assert!(claude.find("Claude user rule.").unwrap() < claude.find("Project rule.").unwrap());
        assert_eq!(rules.journal()["files"][1]["for"], "claude");
        assert_eq!(rules.journal()["files"][2]["for"], "codex");
        assert_eq!(RulesFor::of("claude"), RulesFor::Claude);
        assert_eq!(RulesFor::of("opencode"), RulesFor::Other);
    }

    #[test]
    fn an_override_wins_for_codex_and_claude_local_md_replaces_agents_md_for_claude() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "AGENTS.md", "Agents rule.");
        write(root, "AGENTS.override.md", "Override rule.");
        write(root, "CLAUDE.local.md", "Local rule.");
        write(root, "app/CLAUDE.md", "App Claude rule.");
        write(root, "app/AGENTS.override.md", "App override.");
        let rules = Rules::read(root, "app", &[]);
        let block = |engine| rules.block(engine).unwrap().to_owned();
        let (claude, codex, other) = (
            block(RulesFor::Claude),
            block(RulesFor::Codex),
            block(RulesFor::Other),
        );
        assert!(codex.contains("Override rule.") && codex.contains("App override."));
        assert!(!codex.contains("Agents rule.") && !codex.contains("Local rule."));
        assert!(!codex.contains("App Claude rule."));
        // Claude Code reads no AGENTS.md beside a CLAUDE.local.md, as natively.
        assert!(claude.contains("Local rule.") && !claude.contains("Agents rule."));
        assert!(claude.contains("App Claude rule.") && !claude.contains("override"));
        assert!(other.contains("Agents rule.") && other.contains("App Claude rule."));
        assert!(!other.contains("Override") && !other.contains("Local rule."));
        let journal = rules.journal();
        let audience: Vec<&str> = journal["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["for"].as_str().unwrap_or("all"))
            .collect();
        assert_eq!(audience, ["other", "codex", "claude", "codex", "not_codex"]);
    }

    #[test]
    fn the_rules_are_cut_at_the_limit_and_the_model_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "AGENTS.md", &"é".repeat(RULES_LIMIT / 2 - 10));
        write(root, "sub/AGENTS.md", &"x".repeat(RULES_LIMIT));
        let rules = Rules::read(root, "sub", &[]);
        assert!(rules.truncated);
        assert_eq!(rules.bytes, RULES_LIMIT);
        let block = rules.block(RulesFor::Codex).unwrap();
        assert!(
            block.contains("cut here, at 32768 bytes in all. Left out: the rest of sub/AGENTS.md.")
        );
        assert_eq!(rules.journal()["truncated"], true);
        assert_eq!(rules.journal()["files"][1]["path"], "sub/AGENTS.md");
        // What the model reads of ours never names orcharness beside its sandbox (DEV-ESC-60).
        for text in [HEADER, CHANGED, REMOVED, block] {
            assert_eq!(
                crate::engine::orcharness_kernel_beside_sandbox(text),
                Vec::<String>::new()
            );
        }
    }

    #[test]
    fn a_change_is_seen_by_its_digests() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, "AGENTS.md", "One.");
        let before = Rules::read(root, "", &[]);
        assert!(before.same_as(&before.journal()));
        write(root, "AGENTS.md", "Two.");
        let after = Rules::read(root, "", &[]);
        assert!(!after.same_as(&before.journal()));
        assert!(after.change_note(RulesFor::Codex).contains("Two."));
        std::fs::remove_file(root.join("AGENTS.md")).unwrap();
        let gone = Rules::read(root, "", &[]);
        assert!(!gone.same_as(&after.journal()));
        assert!(gone
            .change_note(RulesFor::Codex)
            .contains("no longer apply"));
        // A journal older than the rules: no file known, none read.
        assert!(gone.same_as(&Value::Null));
    }
}
