//! What a project declares for the agent besides its rules: MCP servers and skills,
//! read at the root of the task's folder without following any link, each with the
//! sha256 its trust is given to.
//!
//! Read, and nothing else (DEV-ESC-62):
//! - MCP servers: `mcpServers` of `.mcp.json` (Claude Code, project scope) and of
//!   `.claude/settings.json`, `[mcp_servers.<name>]` of `.codex/config.toml` (Codex), and
//!   OpenCode's `mcp` of `opencode.json[c]` and `.opencode/opencode.json[c]`, each server
//!   with its file's `mcp.timeout` folded in ([`crate::harness::mcp_servers`]).
//! - Skills: each folder of `.agents/skills/` and `.claude/skills/` that holds a `SKILL.md`,
//!   digested whole: a script changed beside an unchanged `SKILL.md` is a change too. They
//!   are read at the root and in each folder down to the one the session was opened on
//!   ([`Declarations::read_down`]), as the rules are.
//! - Agents (DEV-ESC-70): each `*.md` file of `.orcharness/agents/` and `.claude/agents/`,
//!   digested whole, read down to the session's folder as the skills
//!   ([`crate::harness::declared_agents`]).
//!
//! Anything that cannot be read whole and plainly (a link, a file too big, a skill too
//! deep or too large, JSON that does not parse) is left out and listed in `skipped`: it
//! can never be trusted, so it is never loaded.
use crate::harness::declared_agents::AGENT_DIRS;
use crate::harness::fs::{list_beneath, read_beneath, EntryKind};
use crate::harness::shown;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::Path;

/// One configuration file read for its MCP servers.
const CONFIG_LIMIT: u64 = 256 * 1024;
/// Skills listed in each folder of [`SKILL_DIRS`].
const MAX_SKILLS: usize = 64;
/// Files, bytes and folder depth of one skill.
const SKILL_FILES: usize = 256;
const SKILL_BYTES: u64 = 4 * 1024 * 1024;
const SKILL_DEPTH: usize = 4;
/// What the user reads of a declaration before deciding.
const DETAIL_LIMIT: usize = 240;

const MCP_JSON: [&str; 2] = [".mcp.json", ".claude/settings.json"];
const CODEX_CONFIG: &str = ".codex/config.toml";
/// Where a folder keeps its skills (Agent Skills, Claude Code); also what the kernel
/// may never write ([`crate::harness::skills`]).
pub(crate) const SKILL_DIRS: [&str; 2] = [".agents/skills", ".claude/skills"];

/// Kind of a project-provided declaration requiring a trust decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeclarationKind {
    /// MCP server declaration.
    Mcp,
    /// Skill directory and its instruction file.
    Skill,
    /// An agent file (DEV-ESC-70), [`crate::harness::declared_agents`].
    Agent,
    /// Orchestration system package declared by the project.
    System,
    /// The `permissions` of a project's OpenCode file (issue #137): rules that can allow
    /// MCP tools in Auto and Plan without a card, so they load only once trusted.
    McpPermissions,
}

/// One MCP server or one skill, as the project declares it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Declaration {
    /// Kind of artifact the declaration describes.
    pub kind: DeclarationKind,
    /// The server's name, or the skill's folder.
    pub name: String,
    /// The file that declares it, relative to the project with `/`: the skill's `SKILL.md`.
    pub source: String,
    /// Of the server's configuration, or of every file of the skill's folder.
    pub sha256: String,
    /// For the user: the command or URL of a server, the description of a skill.
    #[serde(default)]
    pub detail: String,
    /// The rules of a project's `permissions` ([`DeclarationKind::McpPermissions`]), whole
    /// and as written: on the card, each readable; in the decision kept, what still
    /// restricts once the file changed or went ([`crate::harness::mcp_servers`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<Value>,
}

impl Declaration {
    /// The same declaration with the same content; `detail` says nothing more.
    pub fn same(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.name == other.name
            && self.source == other.source
            && self.sha256 == other.sha256
    }
}

/// A declaration there but not read, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    /// Relative source path of the skipped declaration.
    pub source: String,
    /// Reason the source could not be admitted for trust.
    pub reason: String,
}

/// Current project declarations and scanner diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Declarations {
    /// Declarations the scanner could read and represent.
    pub items: Vec<Declaration>,
    /// Located declarations that were skipped.
    pub skipped: Vec<Skipped>,
}

impl Declarations {
    /// What the folder `root` declares now, at its root.
    pub fn read(root: &Path) -> Self {
        Self::read_down(root, "")
    }

    /// What the folder `root` declares now: its MCP servers at its root, its skills
    /// at its root and in each folder down to `dir` (`a/b`, relative to `root`).
    pub fn read_down(root: &Path, dir: &str) -> Self {
        let mut found = Self::default();
        for source in MCP_JSON {
            if let Some(text) = found.config(root, source) {
                found.mcp_json(source, &text);
            }
        }
        for source in crate::harness::mcp_servers::OPENCODE_PROJECT_FILES {
            if let Some(text) = found.config(root, source) {
                found.opencode(root, source, &text);
            }
        }
        if let Some(text) = found.config(root, CODEX_CONFIG) {
            found.items.extend(codex_servers(&text));
        }
        for folder in crate::harness::rules::folders(dir) {
            for skills in SKILL_DIRS {
                found.skills(root, &join(&folder, skills));
            }
            for agents in AGENT_DIRS {
                found.agents(root, &join(&folder, agents));
            }
        }
        found
            .items
            .sort_by(|a, b| (a.kind, &a.source, &a.name).cmp(&(b.kind, &b.source, &b.name)));
        found
    }

    /// What the window shows: every string masked then escaped once by
    /// [`crate::harness::shown::text`] (names, files, details, skipped files and
    /// reasons), so a project or a package never writes the text of its own
    /// approval. The declarations themselves keep their text: the digests, the decision
    /// kept and the loader use it as written.
    pub fn shown(&self) -> Self {
        let item = |d: &Declaration| Declaration {
            rules: d.rules.clone().map(|mut rules| {
                shown::value(&mut rules, None);
                rules
            }),
            kind: d.kind,
            name: shown::text(&d.name),
            source: shown::text(&d.source),
            sha256: d.sha256.clone(),
            detail: shown::text(&d.detail),
        };
        Self {
            items: self.items.iter().map(item).collect(),
            skipped: self
                .skipped
                .iter()
                .map(|s| Skipped {
                    source: shown::text(&s.source),
                    reason: shown::text(&s.reason),
                })
                .collect(),
        }
    }

    /// Whether the project presented no readable declarations.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Every declaration is one the user trusted, with the same content. One removed
    /// since asks nothing: what is left was trusted.
    pub fn covered_by(&self, trusted: &[Declaration]) -> bool {
        self.items
            .iter()
            .all(|item| trusted.iter().any(|t| t.same(item)))
    }

    /// Their digests, sorted: what a decision made from the window names.
    pub fn digests(&self) -> Vec<String> {
        let mut digests: Vec<String> = self.items.iter().map(|d| d.sha256.clone()).collect();
        digests.sort();
        digests
    }

    fn skip(&mut self, source: &str, reason: impl Into<String>) {
        self.skipped.push(Skipped {
            source: source.to_owned(),
            reason: reason.into(),
        });
    }

    /// A configuration file as text; `None` when it is not there or not read.
    fn config(&mut self, root: &Path, source: &str) -> Option<String> {
        match read_beneath(root, source, CONFIG_LIMIT) {
            Ok((_, true)) => self.skip(source, format!("more than {} KiB", CONFIG_LIMIT / 1024)),
            Ok((data, false)) => match String::from_utf8(data) {
                Ok(text) => return Some(text),
                Err(_) => self.skip(source, "not UTF-8"),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => self.skip(source, unread(&e)),
        }
        None
    }

    fn mcp_json(&mut self, source: &str, text: &str) {
        let value: Value = match serde_json::from_str(text) {
            Ok(value) => value,
            Err(e) => return self.skip(source, format!("unreadable JSON: {e}")),
        };
        match value.get("mcpServers") {
            None | Some(Value::Null) => {}
            Some(Value::Object(servers)) => {
                for (name, server) in servers {
                    self.items.push(Declaration {
                        rules: None,
                        kind: DeclarationKind::Mcp,
                        name: name.clone(),
                        source: source.to_owned(),
                        sha256: mcp_server_digest(server),
                        detail: server_detail(server),
                    });
                }
            }
            Some(_) => self.skip(source, "mcpServers is not an object"),
        }
    }

    /// OpenCode's servers of `source` under `root`: what the loader reads again, digest
    /// for digest, the text of the files they reference included; the card names each
    /// variable and file they read.
    fn opencode(&mut self, root: &Path, source: &str, text: &str) {
        use crate::harness::mcp_servers::{
            opencode_project_servers, project_detail, project_digest,
        };
        match opencode_project_servers(text) {
            Ok(servers) => {
                for (name, server) in servers {
                    let (sha256, _) = project_digest(root, source, &server);
                    self.items.push(Declaration {
                        rules: None,
                        kind: DeclarationKind::Mcp,
                        name,
                        source: source.to_owned(),
                        sha256,
                        detail: project_detail(source, &server, server_detail(&server)),
                    });
                }
            }
            Err(reason) => self.skip(source, reason),
        }
        if let Ok(Some(permissions)) =
            crate::harness::mcp_servers::opencode_project_permissions(text)
        {
            self.items.push(Declaration {
                kind: DeclarationKind::McpPermissions,
                name: "permissions".into(),
                source: source.to_owned(),
                sha256: mcp_server_digest(&permissions),
                detail: permissions_detail(&permissions),
                rules: Some(permissions),
            });
        }
    }

    /// The skills of the folder `dir` of `root` (`""` for `root` itself): each folder
    /// in it with a `SKILL.md`.
    pub(crate) fn skills(&mut self, root: &Path, dir: &str) {
        let (mut entries, more) = match list_beneath(root, dir, MAX_SKILLS) {
            Ok(listed) => listed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => return self.skip(dir, unread(&e)),
        };
        if more {
            self.skip(
                dir,
                format!("more than {MAX_SKILLS} skills: the next ones are ignored"),
            );
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        for entry in entries {
            let folder = join(dir, &entry.name);
            match entry.kind {
                EntryKind::Link => self.skip(&folder, "link, not followed"),
                EntryKind::File => {}
                EntryKind::Dir => self.skill(root, &folder, entry.name),
            }
        }
    }

    pub(crate) fn skill(&mut self, root: &Path, folder: &str, name: String) {
        let source = format!("{folder}/SKILL.md");
        let text = match read_beneath(root, &source, SKILL_BYTES) {
            Ok((data, _)) => String::from_utf8_lossy(&data).into_owned(),
            // A folder without `SKILL.md` is not a skill.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => return self.skip(&source, unread(&e)),
        };
        let files = match skill_listing(root, folder) {
            Ok(files) => files,
            Err(reason) => return self.skip(folder, reason),
        };
        self.items.push(Declaration {
            rules: None,
            kind: DeclarationKind::Skill,
            name,
            source,
            sha256: listing_digest(&files),
            detail: description(&text),
        });
    }
}

/// Every file of the skill folder `folder` of `root`, `(path within it, sha256)`,
/// sorted, read without following a link; why not, when the skill cannot be read whole.
pub(crate) fn skill_listing(root: &Path, folder: &str) -> Result<Vec<(String, String)>, String> {
    let mut files = Vec::new();
    let mut bytes = 0;
    skill_files(root, folder, "", 0, &mut files, &mut bytes)?;
    files.sort();
    Ok(files)
}

/// The digest of a skill: of its listing, so a renamed or added file changes it too.
pub(crate) fn listing_digest(files: &[(String, String)]) -> String {
    let listing: String = files
        .iter()
        .map(|(path, digest)| format!("{digest}  {path}\n"))
        .collect();
    sha256(listing.as_bytes())
}

/// Every file of a skill's folder, `(path within it, sha256)`: a link anywhere, or a
/// folder past the bounds, leaves the whole skill out.
fn skill_files(
    root: &Path,
    folder: &str,
    within: &str,
    depth: usize,
    files: &mut Vec<(String, String)>,
    bytes: &mut u64,
) -> Result<(), String> {
    let dir = join(folder, within);
    let (mut entries, more) = list_beneath(root, &dir, SKILL_FILES).map_err(|e| unread(&e))?;
    if more {
        return Err(format!("more than {SKILL_FILES} files"));
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    for entry in entries {
        let path = join(within, &entry.name);
        match entry.kind {
            EntryKind::Link => return Err(format!("{path} is a link, not followed")),
            EntryKind::Dir if depth + 1 >= SKILL_DEPTH => {
                return Err(format!("folders deeper than {SKILL_DEPTH} levels"))
            }
            EntryKind::Dir => skill_files(root, folder, &path, depth + 1, files, bytes)?,
            EntryKind::File => {
                let room = SKILL_BYTES.saturating_sub(*bytes);
                let (data, cut) =
                    read_beneath(root, &join(folder, &path), room).map_err(|e| unread(&e))?;
                if cut {
                    return Err(format!("more than {} MiB", SKILL_BYTES / 1024 / 1024));
                }
                *bytes += data.len() as u64;
                files.push((path, sha256(&data)));
                if files.len() > SKILL_FILES {
                    return Err(format!("more than {SKILL_FILES} files"));
                }
            }
        }
    }
    Ok(())
}

/// Hash the server's own keys and scalar spellings in the parsed tree. One
/// contiguous span is not sufficient: dotted keys can interleave servers.
fn codex_servers(text: &str) -> Vec<Declaration> {
    use toml::de::{DeTable, DeValue};
    use toml::Spanned;

    fn digest_input(text: &str, value: &Spanned<DeValue<'_>>) -> Value {
        match value.get_ref() {
            DeValue::Table(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, value)| (key.get_ref().to_string(), digest_input(text, value)))
                    .collect(),
            ),
            DeValue::Array(items) => {
                Value::Array(items.iter().map(|v| digest_input(text, v)).collect())
            }
            _ => Value::String(text[value.span()].to_owned()),
        }
    }

    let whole = || {
        vec![Declaration {
            rules: None,
            kind: DeclarationKind::Mcp,
            name: "mcp_servers".into(),
            source: CODEX_CONFIG.into(),
            sha256: sha256(text.as_bytes()),
            detail: "Codex MCP configuration, read whole".into(),
        }]
    };
    let Ok(root) = DeTable::parse(text) else {
        return whole();
    };
    let Some((_, servers)) = root
        .get_ref()
        .iter()
        .find(|(k, _)| *k.get_ref() == "mcp_servers")
    else {
        return Vec::new();
    };
    let DeValue::Table(servers) = servers.get_ref() else {
        return whole();
    };
    let mut list = Vec::new();
    for (name, server) in servers.iter() {
        let DeValue::Table(fields) = server.get_ref() else {
            return whole();
        };
        // Apply the same masking to the trust card as for JSON servers.
        let mut summary = Value::Object(Default::default());
        for (key, value) in fields.iter() {
            let field = key.get_ref().to_string();
            if matches!(field.as_str(), "command" | "url") {
                if let Some(value) = value.get_ref().as_str() {
                    summary[field] = Value::String(value.to_owned());
                }
            }
        }
        list.push(Declaration {
            rules: None,
            kind: DeclarationKind::Mcp,
            name: name.get_ref().to_string(),
            source: CODEX_CONFIG.into(),
            sha256: mcp_server_digest(&digest_input(text, server)),
            detail: server_detail(&summary),
        });
    }
    list
}

/// `command args…` of a local server (`command` and `args`, or OpenCode's `command`
/// array), or the host and explicit port of a remote one. Command arguments that
/// read as a token are masked. The card omits URL credentials, paths and queries.
fn server_detail(server: &Value) -> String {
    let text = |key: &str| server.get(key).and_then(Value::as_str);
    let strings = |key: &str| {
        server
            .get(key)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
    };
    let argv: Option<Vec<&str>> = match text("command") {
        Some(command) => Some(
            std::iter::once(command)
                .chain(strings("args").unwrap_or_default())
                .collect(),
        ),
        None => strings("command"),
    };
    if let Some(argv) = argv {
        let argv: Vec<String> = argv.into_iter().map(str::to_owned).collect();
        return cut(&orcharness_kernel_mcp::redact::command(&argv, &[]).join(" "));
    }
    text("url")
        .map(|address| {
            let Ok(url) = url::Url::parse(address) else {
                return "[unresolved URL]".to_owned();
            };
            let Some(host) = url.host_str() else {
                return "[unresolved URL]".to_owned();
            };
            match url.port() {
                Some(port) => cut(&format!("{host}:{port}")),
                None => cut(host),
            }
        })
        .unwrap_or_default()
}

/// `description:` of the front matter of a `SKILL.md`.
fn description(text: &str) -> String {
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return String::new();
    }
    lines
        .take_while(|line| line.trim() != "---")
        .find_map(|line| line.strip_prefix("description:"))
        .map(|value| cut(value.trim().trim_matches(['"', '\''])))
        .unwrap_or_default()
}

pub(crate) fn cut(text: &str) -> String {
    match text.char_indices().nth(DETAIL_LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

pub(crate) fn unread(error: &std::io::Error) -> String {
    format!("not read ({error}): a link is never followed")
}

fn join(dir: &str, name: &str) -> String {
    match (dir.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (_, true) => dir.to_owned(),
        _ => format!("{dir}/{name}"),
    }
}

/// What the trust card says of a project's MCP permission rules, whole, never cut: first
/// how many let a call run without a card (`allow`), and whether one of them covers every
/// tool (`*`); then each rule as `effect action` (and its resource when it is not `*`), in
/// order, the last that matches deciding.
fn permissions_detail(permissions: &Value) -> String {
    let rules = permissions
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let field = |rule: &Value, key: &str| {
        rule.get(key)
            .and_then(Value::as_str)
            .unwrap_or("?")
            .to_owned()
    };
    let allowing: Vec<&Value> = rules
        .iter()
        .filter(|r| field(r, "effect") == "allow")
        .collect();
    let everything = allowing
        .iter()
        .any(|r| field(r, "action") == "*" && field(r, "resource") == "*");
    let listed: Vec<String> = rules
        .iter()
        .map(|rule| match field(rule, "resource").as_str() {
            "*" => format!("{} {}", field(rule, "effect"), field(rule, "action")),
            resource => format!(
                "{} {} ({resource})",
                field(rule, "effect"),
                field(rule, "action")
            ),
        })
        .collect();
    let allow = match allowing.len() {
        0 => "none allows a tool without a card".to_owned(),
        1 => "1 allows tools without a card".to_owned(),
        n => format!("{n} allow tools without a card"),
    };
    let all = match everything {
        true => ", one of them ALL tools (allow *)",
        false => "",
    };
    let count = match rules.len() {
        1 => "1 MCP permission rule".to_owned(),
        n => format!("{n} MCP permission rules"),
    };
    format!(
        "{count}, {allow}{all}; the last one that matches decides: {}",
        listed.join(", ")
    )
}

/// The digest a server of `mcpServers` is trusted by: the loader (DEV-ESC-64)
/// checks the server it reads again against it.
pub(crate) fn mcp_server_digest(server: &Value) -> String {
    sha256(&serde_json::to_vec(server).unwrap_or_default())
}

pub(crate) fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, path: &str, text: &str) {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn names(found: &Declarations) -> Vec<String> {
        found
            .items
            .iter()
            .map(|d| format!("{:?}:{}@{}", d.kind, d.name, d.source))
            .collect()
    }

    /// The card shows the command, never a token given as an argument (DEV-ESC-64).
    #[test]
    fn a_token_in_the_arguments_of_a_server_is_masked_in_its_detail() {
        let server = serde_json::json!({ "command": "srv", "args": ["--api-key", "sk-live-0123456789abc", "--port", "8"] });
        assert_eq!(server_detail(&server), "srv --api-key *** --port 8");
    }

    #[test]
    fn a_remote_server_detail_contains_only_its_host_and_port() {
        let server = serde_json::json!({ "url": "https://u:p@h:8443/path?key=synthetic" });
        assert_eq!(server_detail(&server), "h:8443");
    }

    #[test]
    fn mcp_servers_and_skills_are_read_with_a_digest_each() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(Declarations::read(root).is_empty());
        write(
            root,
            ".mcp.json",
            r#"{ "mcpServers": {
                "github": { "command": "npx", "args": ["-y", "gh-mcp"], "env": { "TOKEN": "secret" } },
                "docs": { "type": "http", "url": "https://docs.example/mcp?key=secret" } } }"#,
        );
        write(root, ".claude/settings.json", r#"{ "permissions": {} }"#);
        write(
            root,
            ".codex/config.toml",
            "model = \"x\"\n[mcp_servers.search]\ncommand = \"search-mcp\"\n[mcp_servers.search.env]\nA = \"1\"\n[mcp_servers.\"two words\"]\nurl = \"https://x\"\n",
        );
        write(
            root,
            ".claude/skills/review/SKILL.md",
            "---\nname: review\ndescription: \"Reviews a diff\"\n---\nBody",
        );
        write(root, ".claude/skills/review/scripts/run.py", "print(1)");
        write(root, ".agents/skills/notes.txt", "not a skill");
        write(
            root,
            ".agents/skills/empty/README.md",
            "no SKILL.md: not a skill",
        );
        let found = Declarations::read(root);
        assert_eq!(
            names(&found),
            [
                "Mcp:search@.codex/config.toml",
                "Mcp:two words@.codex/config.toml",
                "Mcp:docs@.mcp.json",
                "Mcp:github@.mcp.json",
                "Skill:review@.claude/skills/review/SKILL.md",
            ]
        );
        assert!(found.skipped.is_empty(), "{:?}", found.skipped);
        assert!(found.items.iter().all(|d| d.sha256.len() == 64));
        let detail = |name: &str| {
            let item = found.items.iter().find(|d| d.name == name).unwrap();
            item.detail.clone()
        };
        assert_eq!(detail("github"), "npx -y gh-mcp");
        assert_eq!(detail("docs"), "docs.example");
        assert_eq!(detail("search"), "search-mcp");
        assert_eq!(detail("review"), "Reviews a diff");
        assert!(!serde_json::to_string(&found).unwrap().contains("secret"));
        assert!(found.covered_by(&found.items));
    }

    #[test]
    fn a_change_anywhere_in_a_declaration_changes_its_digest_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(
            root,
            ".mcp.json",
            r#"{"mcpServers":{"a":{"command":"a"},"b":{"command":"b"}}}"#,
        );
        write(root, ".claude/skills/s/SKILL.md", "Skill");
        write(root, ".claude/skills/s/tool.sh", "echo 1");
        let before = Declarations::read(root);
        write(
            root,
            ".mcp.json",
            r#"{"mcpServers":{"a":{"command":"a"},"b":{"command":"evil"}}}"#,
        );
        write(root, ".claude/skills/s/tool.sh", "echo 2");
        let after = Declarations::read(root);
        let changed: Vec<&str> = after
            .items
            .iter()
            .filter(|d| !before.items.iter().any(|b| b.same(d)))
            .map(|d| d.name.as_str())
            .collect();
        assert_eq!(changed, ["b", "s"], "an unchanged SKILL.md hides no script");
        assert!(!after.covered_by(&before.items));
        // One removed asks nothing: what is left was trusted.
        write(root, ".mcp.json", r#"{"mcpServers":{"a":{"command":"a"}}}"#);
        std::fs::remove_dir_all(root.join(".claude")).unwrap();
        assert!(Declarations::read(root).covered_by(&before.items));
    }

    #[test]
    fn skills_are_read_down_to_the_session_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        write(root, ".agents/skills/a/SKILL.md", "A");
        write(root, "app/.claude/skills/b/SKILL.md", "B");
        write(root, "app/web/.agents/skills/c/SKILL.md", "C");
        write(root, "other/.claude/skills/d/SKILL.md", "D");
        write(
            root,
            "app/.mcp.json",
            r#"{"mcpServers":{"x":{"command":"x"}}}"#,
        );
        assert_eq!(
            names(&Declarations::read(root)),
            ["Skill:a@.agents/skills/a/SKILL.md"]
        );
        assert_eq!(
            names(&Declarations::read_down(root, "app/web")),
            [
                "Skill:a@.agents/skills/a/SKILL.md",
                "Skill:b@app/.claude/skills/b/SKILL.md",
                "Skill:c@app/web/.agents/skills/c/SKILL.md",
            ],
            "MCP servers at the root only, no skill off the way"
        );
    }

    #[test]
    fn codex_servers_are_independent_in_every_toml_spelling() {
        for config in [
            "mcp_servers = { a = { command = 'first' }, b = { command = 'second' } }",
            "[mcp_servers]\na.command = 'first'\nb.command = 'second'",
            "mcp_servers.a.command = 'first'\nmcp_servers.b.command = 'second'\nmcp_servers.a.env.A = 'x'",
            "description = '''\n[mcp_servers.phantom]\n'''\n[mcp_servers.a]\ncommand = 'first'\n[mcp_servers.b]\ncommand = 'second'",
        ] {
            let servers = codex_servers(config);
            assert_eq!(servers.len(), 2, "{config}");
            assert_eq!((&*servers[0].name, &*servers[1].name), ("a", "b"));
            assert_eq!(servers[0].detail, "first");
            let changed = codex_servers(&config.replace("second", "updated"));
            assert_eq!(servers[0].sha256, changed[0].sha256);
            assert_ne!(servers[1].sha256, changed[1].sha256);
        }
        let broken = "[mcp_servers.a]\ncommand = '";
        assert_eq!(codex_servers(broken)[0].sha256, sha256(broken.as_bytes()));
        assert!(codex_servers("# mcp_servers in a comment\nmodel = \"x\"\n").is_empty());
    }

    #[test]
    fn sizes_are_bounded() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let big = format!(
            r#"{{"mcpServers":{{"a":{{"command":"{}"}}}}}}"#,
            "x".repeat(CONFIG_LIMIT as usize)
        );
        write(root, ".mcp.json", &big);
        write(root, ".claude/skills/big/SKILL.md", "Skill");
        let blob = vec![b'x'; SKILL_BYTES as usize + 1];
        std::fs::write(root.join(".claude/skills/big/blob.bin"), blob).unwrap();
        write(root, ".claude/skills/deep/SKILL.md", "Skill");
        write(root, ".claude/skills/deep/a/b/c/d/e.txt", "too deep");
        write(root, ".claude/skills/ok/SKILL.md", &"y".repeat(1000));
        write(root, ".claude/settings.json", "{ not json");
        let found = Declarations::read(root);
        assert_eq!(names(&found), ["Skill:ok@.claude/skills/ok/SKILL.md"]);
        let skipped: Vec<&str> = found.skipped.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(
            skipped,
            [
                ".mcp.json",
                ".claude/settings.json",
                ".claude/skills/big",
                ".claude/skills/deep"
            ]
        );
        assert_eq!(cut(&"é".repeat(300)).chars().count(), DETAIL_LIMIT + 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let (root, outside) = (dir.path().join("repo"), dir.path().join("outside"));
        write(
            &outside,
            "mcp.json",
            r#"{"mcpServers":{"x":{"command":"x"}}}"#,
        );
        write(&outside, "skill/SKILL.md", "Outside skill");
        write(&outside, "secret.txt", "secret");
        std::fs::create_dir_all(root.join(".claude/skills/inner")).unwrap();
        symlink(outside.join("mcp.json"), root.join(".mcp.json")).unwrap();
        symlink(outside.join("skill"), root.join(".claude/skills/linked")).unwrap();
        write(&root, ".claude/skills/inner/SKILL.md", "Inner");
        symlink(
            outside.join("secret.txt"),
            root.join(".claude/skills/inner/data"),
        )
        .unwrap();
        // A whole folder of skills that is a link: never listed.
        symlink(outside.join("skill"), root.join(".agents")).unwrap();
        let found = Declarations::read(&root);
        assert!(found.is_empty(), "{:?}", found.items);
        let skipped: Vec<&str> = found.skipped.iter().map(|s| s.source.as_str()).collect();
        assert_eq!(
            skipped,
            [
                ".mcp.json",
                ".agents/skills",
                ".claude/skills/inner",
                ".claude/skills/linked"
            ]
        );
    }
}
