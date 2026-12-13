//! The declared agents of a task as resolved at one moment: each file read again and
//! checked against the digest it was trusted with, its model resolved, what the task's
//! model reads of them, and what the journal keeps (`agents.loaded`).
use super::declare::AGENT_FILE_LIMIT;
use super::file::{parse, Format};
use super::model::{resolve, Catalogs, Resolved};
use crate::harness::agents::AgentSource;
use crate::harness::fs::{list_beneath, read_beneath, EntryKind};
use crate::harness::trust::declare::sha256;
use crate::harness::{Declaration, DeclarationKind, Skills};
use serde::Serialize;
use serde_json::{json, Value};
use std::cmp::Reverse;
use std::path::Path;

/// The list of agents in the instructions of the task's engine. Beyond it the list is
/// cut, and both the model and the user are told; `delegate` still finds them all.
pub const AGENTS_LIMIT: usize = 4 * 1024;
/// Agent files read in the user's folder.
const MAX_USER_AGENTS: usize = 64;

const HEADER: &str = "# Agents\n\nThese agents are declared for `delegate`. To run one, give its name as \
`agent` instead of an `engine`: it works with its own instructions and model, read-only like every sub-agent, so \
your `prompt` only says what to do this time. When one fits the work, prefer it to a bare engine.";
const CHANGED: &str =
    "The agents declared for `delegate` changed since your instructions were written. From \
now on they are as follows, and replace the earlier list:";
const REMOVED: &str =
    "No declared agent is available any more: the agents listed earlier no longer apply.";

/// Shipped with orcharness, in its binary: never read from the user's folders.
const BUILTIN: [(&str, &str); 1] = [("codex-review", include_str!("codex-review.md"))];

/// Supplied source of a declared agent's instructions and model settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentOrigin {
    /// The task's folder, trusted by the user (DEV-ESC-62).
    Project,
    /// The user's folder, for every project.
    User,
    /// Shipped with orcharness.
    Builtin,
    /// Agent definition imported with the bound orchestration system.
    System,
}

/// One declared agent, resolved: what the journal keeps of its profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeclaredAgent {
    /// Name accepted by the harness's delegation tools.
    pub name: String,
    /// Summary taken from the agent's declaration.
    pub description: String,
    /// Its file: relative to the task's folder with `/`, absolute for the user's,
    /// `orcharness:<name>` for one shipped with orcharness.
    pub path: String,
    /// Source that supplied the declaration.
    pub origin: AgentOrigin,
    /// Digest of the declaration bytes used to detect changes.
    pub sha256: String,
    /// `model:` as written, empty when absent.
    pub model_spec: String,
    /// What it runs on: engine, model and effort, `null` for the engine's default.
    #[serde(flatten)]
    pub runs_on: Resolved,
    /// `read`, or `write` for an agent that may work as a worker (`spawn_task`, DEV-ESC-71);
    /// `delegate` runs either read-only.
    pub access: &'static str,
    /// The task's skills it may load; `None`: all of them.
    pub skills: Option<Vec<String>>,
    /// The task's MCP servers it names.
    pub mcp: Vec<String>,
    /// Its instructions, the body of its file: never journaled, its digest says which.
    #[serde(skip)]
    pub instructions: String,
}

/// An agent there but not loaded as written, and why, for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AgentWarning {
    /// Path of the declaration that could not be loaded as written.
    pub path: String,
    /// Explanation of the omitted or adjusted agent entry.
    pub reason: String,
}

/// Resolved agent catalog and any diagnostics for the current task.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeclaredAgents {
    /// Agents admitted for the task's current engine and mode.
    pub agents: Vec<DeclaredAgent>,
    /// Located declarations that could not be loaded as written.
    pub warnings: Vec<AgentWarning>,
    /// For the model; `None` without any agent.
    block: Option<String>,
    /// Size in bytes of the catalog text prepared for the engine.
    pub bytes: usize,
    /// Whether the model's catalog exceeded its text bound.
    pub truncated: bool,
    /// Agents not loaded because their engine acts outside the isolated kernel of a
    /// kernel-isolated session ([`AgentSource::withheld`]): `delegate` and `spawn_task`
    /// say why when the model names one.
    pub withheld: Vec<String>,
}

/// What the agents of a task are resolved against.
pub(in crate::harness) struct Context<'a> {
    /// The task's folder.
    pub root: &'a Path,
    /// What the user trusted of it ([`crate::harness::Harness::trusted_declarations`]).
    pub trusted: &'a [Declaration],
    /// The user's agents folder.
    pub user: Option<&'a Path>,
    /// The task's skills and MCP servers: an agent never gets more.
    pub skills: &'a Skills,
    pub mcp: &'a [String],
    pub source: &'a dyn AgentSource,
    pub system: Option<&'a crate::harness::systems::BoundSystem>,
}

/// A file to read: where, how its keys read, and the digest it must still have.
struct Candidate {
    path: String,
    origin: AgentOrigin,
    format: Format,
    read: Box<dyn Fn() -> Result<Vec<u8>, String>>,
    sha256: Option<String>,
}

impl DeclaredAgents {
    /// The agents of a task: the project's it trusted, deepest folder first, then the
    /// user's, then orcharness's. A name used twice keeps the first.
    pub(in crate::harness) fn resolve(at: &Context<'_>) -> Self {
        let mut warnings = Vec::new();
        let mut candidates = Vec::new();
        if let Some(system) = at.system {
            for name in &system.manifest.agents {
                let path = format!("agents/{name}.md");
                let data = system
                    .snapshot
                    .text(&path)
                    .map(|text| text.as_bytes().to_vec());
                candidates.push(Candidate {
                    path: format!("system:{}/{path}", system.binding.id),
                    origin: AgentOrigin::System,
                    format: Format::Orcharness,
                    read: Box::new(move || data.clone()),
                    sha256: None,
                });
            }
        }
        candidates.extend(project_candidates(at.root, at.trusted));
        if let Some(user) = at.user {
            candidates.extend(user_candidates(user, &mut warnings));
        }
        candidates.extend(BUILTIN.iter().map(|(name, text)| Candidate {
            path: format!("orcharness:{name}"),
            origin: AgentOrigin::Builtin,
            format: Format::Orcharness,
            read: Box::new(|| Ok(text.as_bytes().to_vec())),
            sha256: None,
        }));
        let mut catalogs = Catalogs::default();
        let mut agents: Vec<DeclaredAgent> = Vec::new();
        let outside = at.source.withheld();
        let mut withheld = Vec::new();
        for candidate in candidates {
            let mut warn = |reason: String| {
                warnings.push(AgentWarning {
                    path: candidate.path.clone(),
                    reason,
                })
            };
            let data = match (candidate.read)() {
                Ok(data) => data,
                Err(reason) => {
                    warn(reason);
                    continue;
                }
            };
            let digest = sha256(&data);
            if candidate.sha256.as_ref().is_some_and(|d| *d != digest) {
                warn("changed since it was read: it comes back at the next message".into());
                continue;
            }
            let Ok(text) = String::from_utf8(data) else {
                warn("not UTF-8".into());
                continue;
            };
            let file = match parse(&text, candidate.format) {
                Ok(file) => file,
                Err(reason) => {
                    warn(reason);
                    continue;
                }
            };
            if candidate.origin != AgentOrigin::System
                && at
                    .system
                    .is_some_and(|system| system.manifest.agents.contains(&file.name))
            {
                warn(format!("the system reserves the name {}", file.name));
                continue;
            }
            if let Some(kept) = agents.iter().find(|a| a.name == file.name) {
                warn(format!("same name as {}, which wins", kept.path));
                continue;
            }
            let engine = file.model.engine().unwrap_or(at.source.home_engine());
            if outside.iter().any(|e| e == engine) {
                warn(format!(
                    "engine \"{engine}\" outside the isolated kernel: an isolated session does not start it, agent not loaded"
                ));
                withheld.push(file.name);
                continue;
            }
            let runs_on = match resolve(&file.model, at.source, &mut catalogs) {
                Ok((runs_on, warning)) => {
                    warning.into_iter().for_each(&mut warn);
                    runs_on
                }
                Err(reason) => {
                    warn(reason);
                    continue;
                }
            };
            file.notes.iter().cloned().for_each(&mut warn);
            let skills = file.skills.map(|names| {
                let (known, unknown): (Vec<String>, Vec<String>) = names
                    .into_iter()
                    .partition(|name| at.skills.skills.iter().any(|s| s.name == *name));
                for name in unknown {
                    warn(format!("skill \"{name}\" missing from the task: ignored"));
                }
                known
            });
            let (mcp, unknown): (Vec<String>, Vec<String>) =
                file.mcp.into_iter().partition(|name| at.mcp.contains(name));
            for name in unknown {
                warn(format!(
                    "MCP server \"{name}\" missing from the task: ignored"
                ));
            }
            if !mcp.is_empty() {
                warn(format!(
                    "MCP servers {}: a sub-agent does not call them yet, as each call needs a card",
                    mcp.join(", ")
                ));
            }
            agents.push(DeclaredAgent {
                name: file.name,
                description: file.description,
                path: candidate.path.clone(),
                origin: candidate.origin,
                sha256: digest,
                model_spec: file.model_text,
                runs_on,
                access: if file.writes { "write" } else { "read" },
                skills,
                mcp,
                instructions: file.instructions,
            });
        }
        Self {
            withheld,
            ..Self::assemble(agents, warnings)
        }
    }

    fn assemble(agents: Vec<DeclaredAgent>, warnings: Vec<AgentWarning>) -> Self {
        let mut block = String::from(HEADER);
        let (mut bytes, mut truncated) = (0, false);
        for (index, agent) in agents.iter().enumerate() {
            let description = agent.description.split_whitespace().collect::<Vec<_>>();
            let entry = format!(
                "\n\n<agent name=\"{}\">{}</agent>",
                agent.name,
                description.join(" ")
            );
            if bytes + entry.len() > AGENTS_LIMIT {
                truncated = true;
                let left: Vec<&str> = agents[index..].iter().map(|a| a.name.as_str()).collect();
                block += &format!(
                    "\n\n[Note: the list of agents is cut here, at {AGENTS_LIMIT} bytes. Left out: {}. \
`delegate` runs them all the same.]",
                    left.join(", ")
                );
                break;
            }
            bytes += entry.len();
            block += &entry;
        }
        Self {
            block: (!agents.is_empty()).then_some(block),
            agents,
            warnings,
            bytes,
            truncated,
            withheld: Vec::new(),
        }
    }

    /// For the instructions of the task's engine; `None` without any agent.
    pub fn block(&self) -> Option<&str> {
        self.block.as_deref()
    }

    /// Whether the catalog contains neither resolved agents nor warnings.
    pub fn is_empty(&self) -> bool {
        self.agents.is_empty() && self.warnings.is_empty()
    }

    /// Looks up a resolved declaration by its stable agent name.
    pub fn find(&self, name: &str) -> Option<&DeclaredAgent> {
        self.agents.iter().find(|a| a.name == name)
    }

    /// What `agents.loaded` keeps: each profile, never its instructions.
    pub fn journal(&self) -> Value {
        json!({
            "agents": self.agents, "warnings": self.warnings,
            "bytes": self.bytes, "limit": AGENTS_LIMIT, "truncated": self.truncated,
        })
    }

    /// The same as journaled; a journal without any (`Null`) holds no agent.
    pub fn same_as(&self, journaled: &Value) -> bool {
        match journaled.is_null() {
            true => self.is_empty(),
            false => self.journal() == *journaled,
        }
    }

    /// For the engine, ahead of the next message, once the agents changed.
    pub fn change_note(&self) -> String {
        match self.block() {
            Some(block) => format!("{CHANGED}\n\n{block}"),
            None => REMOVED.to_owned(),
        }
    }
}

/// The trusted agent files of the task's folder, the deepest folder first, orcharness's
/// format before Claude Code's in one folder.
fn project_candidates(root: &Path, trusted: &[Declaration]) -> Vec<Candidate> {
    let mut files: Vec<&Declaration> = trusted
        .iter()
        .filter(|d| d.kind == DeclarationKind::Agent)
        .collect();
    files.sort_by_key(|d| {
        let format = Format::of(&d.source);
        let depth = d.source.split('/').count();
        (
            Reverse(depth),
            format == Format::ClaudeCode,
            d.source.clone(),
        )
    });
    files
        .into_iter()
        .map(|d| {
            let (root, source) = (root.to_path_buf(), d.source.clone());
            Candidate {
                path: d.source.clone(),
                origin: AgentOrigin::Project,
                format: Format::of(&d.source),
                read: Box::new(move || read_file(&root, &source)),
                sha256: Some(d.sha256.clone()),
            }
        })
        .collect()
}

/// The `*.md` files of the user's folder `dir`, read beneath it without following a link
/// once in it (the folder itself may be a link: it is the user's).
fn user_candidates(dir: &Path, warnings: &mut Vec<AgentWarning>) -> Vec<Candidate> {
    let shown = dir.display().to_string();
    let root = match orcharness_kernel_platform::canonicalize(dir) {
        Ok(root) => root,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            warnings.push(AgentWarning {
                path: shown,
                reason: format!("unreadable folder ({e})"),
            });
            return Vec::new();
        }
    };
    let (mut entries, more) = match list_beneath(&root, "", MAX_USER_AGENTS) {
        Ok(listed) => listed,
        Err(e) => {
            warnings.push(AgentWarning {
                path: shown,
                reason: format!("unreadable folder ({e})"),
            });
            return Vec::new();
        }
    };
    if more {
        warnings.push(AgentWarning {
            path: shown,
            reason: format!("more than {MAX_USER_AGENTS} agents: the next ones are ignored"),
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    entries
        .into_iter()
        .filter(|e| e.name.ends_with(".md") && e.kind != EntryKind::Dir)
        .map(|entry| {
            let path = root.join(&entry.name).display().to_string();
            let (root, name, link) = (root.clone(), entry.name, entry.kind == EntryKind::Link);
            Candidate {
                path,
                origin: AgentOrigin::User,
                format: Format::Orcharness,
                read: Box::new(move || match link {
                    true => Err("link, not followed".into()),
                    false => read_file(&root, &name),
                }),
                sha256: None,
            }
        })
        .collect()
}

fn read_file(root: &Path, source: &str) -> Result<Vec<u8>, String> {
    match read_beneath(root, source, AGENT_FILE_LIMIT) {
        Ok((_, true)) => Err(format!("more than {} KiB", AGENT_FILE_LIMIT / 1024)),
        Ok((data, false)) => Ok(data),
        Err(e) => Err(format!("non lu ({e})")),
    }
}
