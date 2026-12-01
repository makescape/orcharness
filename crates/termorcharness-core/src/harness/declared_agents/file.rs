//! One agent file: its front matter (the same YAML subset as a `SKILL.md`) and its body,
//! the agent's instructions. Two formats share the keys: termorcharness's (`.termorcharness/agents`, the
//! user's folder, the agents shipped with termorcharness) and Claude Code's (`.claude/agents`),
//! whose own keys keep their meaning there:
//!
//! - `model`: unqualified, a model of Claude Code (`sonnet`, `haiku`, an id), as in its
//!   files; termorcharness's format asks `engine:model`, `strong` or `fast`.
//! - `tools` listing a writing tool, or `permissionMode` letting it edit: the agent writes,
//!   as termorcharness's `access: write` says. It may then work as a worker (`spawn_task`), with a
//!   worktree of its own; `delegate` still runs it read-only, like every sub-agent.
//! - `mcpServers`: the servers it may use, by name; one defined inline is left out.
//!
//! Keys termorcharness does not use (`color`, `hooks`, `memory`…) are ignored, never an error.
use super::model::ModelSpec;
use crate::harness::skills::frontmatter::{check_name_format, split};

/// Of a description, as for a skill.
const DESCRIPTION_LIMIT: usize = 1024;
/// Of the instructions, the body of the file: beyond, cut and said.
pub(super) const INSTRUCTIONS_LIMIT: usize = 16 * 1024;
/// Claude Code's tools that change files.
const WRITING_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
/// Claude Code's permission modes that let an agent change files.
const WRITING_MODES: [&str; 2] = ["acceptEdits", "bypassPermissions"];

/// Where a file comes from decides how its keys read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    Termorcharness,
    ClaudeCode,
}

impl Format {
    /// The format of a project file, by its folder.
    pub(super) fn of(source: &str) -> Self {
        match source.starts_with(".claude/agents/") || source.contains("/.claude/agents/") {
            true => Self::ClaudeCode,
            false => Self::Termorcharness,
        }
    }
}

/// What termorcharness uses of an agent file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct AgentFile {
    pub name: String,
    pub description: String,
    pub model: ModelSpec,
    /// As written, for the journal: `strong`, `codex:gpt-6`, empty when absent.
    pub model_text: String,
    /// The skills of the task it may load; `None`: all of them.
    pub skills: Option<Vec<String>>,
    /// The MCP servers of the task it names.
    pub mcp: Vec<String>,
    pub instructions: String,
    /// What the file asks that termorcharness does not do, for the user: never a stop.
    pub notes: Vec<String>,
    /// `access: write`, or a writing tool or mode of Claude Code: it may be a worker.
    pub writes: bool,
}

/// The agent written in `text`; why not, in French, for the user.
pub(super) fn parse(text: &str, format: Format) -> Result<AgentFile, String> {
    let (fields, body) = split(text)?;
    let field = |key: &str| {
        fields
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let name = field("name").ok_or("name manque dans l'en-tête")?;
    check_name_format(&name)?;
    let description = field("description").ok_or("description manque dans l'en-tête")?;
    if description.chars().count() > DESCRIPTION_LIMIT {
        return Err(format!(
            "description de plus de {DESCRIPTION_LIMIT} caractères"
        ));
    }
    let mut notes = Vec::new();
    let model_text = field("model").unwrap_or_default();
    let model = ModelSpec::parse(&model_text, format).unwrap_or_else(|reason| {
        notes.push(reason);
        ModelSpec::Inherit
    });
    let writes = wants_to_write(&field, format);
    let mcp_key = match format {
        Format::ClaudeCode if field("mcp").is_none() => "mcpServers",
        _ => "mcp",
    };
    let mut mcp = Vec::new();
    for item in field(mcp_key).map(|v| list(&v)).unwrap_or_default() {
        match item.contains(':') || item.contains('{') {
            true => notes.push(format!(
                "serveur MCP « {item} » défini dans le fichier : ignoré, un agent n'utilise que ceux de la tâche"
            )),
            false => mcp.push(item),
        }
    }
    let mut instructions = body.trim().to_owned();
    if instructions.len() > INSTRUCTIONS_LIMIT {
        let cut = (0..=INSTRUCTIONS_LIMIT)
            .rev()
            .find(|i| instructions.is_char_boundary(*i))
            .unwrap_or(0);
        instructions.truncate(cut);
        notes.push(format!(
            "consigne coupée à {} Kio",
            INSTRUCTIONS_LIMIT / 1024
        ));
    }
    Ok(AgentFile {
        name,
        description,
        model,
        model_text,
        skills: field("skills").map(|v| list(&v)),
        mcp,
        instructions,
        notes,
        writes,
    })
}

/// `access: write` in termorcharness's format; a writing tool or mode in Claude Code's.
fn wants_to_write(field: &dyn Fn(&str) -> Option<String>, format: Format) -> bool {
    if field("access").is_some_and(|access| access != "read") {
        return true;
    }
    if format != Format::ClaudeCode {
        return false;
    }
    let tools = field("tools").map(|v| list(&v)).unwrap_or_default();
    let writes = tools.iter().any(|t| WRITING_TOOLS.contains(&t.as_str()));
    let mode = field("permissionMode").unwrap_or_default();
    writes || WRITING_MODES.contains(&mode.as_str())
}

/// `[a, b]`, `a, b`, or a block sequence (`- a` lines): the items, unquoted.
pub(super) fn list(value: &str) -> Vec<String> {
    let value = value.trim();
    let inner = value
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .unwrap_or(value);
    let items: Vec<&str> = match inner.contains('\n') {
        true => inner
            .lines()
            .map(|l| l.trim().trim_start_matches('-'))
            .collect(),
        false => inner.split(',').collect(),
    };
    items
        .into_iter()
        .map(|item| item.trim().trim_matches(['"', '\'']).trim().to_owned())
        .filter(|item| !item.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_termorcharness_agent_gives_its_model_skills_servers_and_instructions() {
        let text = "---\nname: reviewer\ndescription: Reviews the changes.\nmodel: codex:strong\n\
skills: [review, notes]\nmcp:\n  - github\n  - \"docs\"\naccess: read\ncolor: blue\n---\n\n# Reviewer\n\nRead the diff.\n";
        let agent = parse(text, Format::Termorcharness).unwrap();
        assert_eq!(agent.name, "reviewer");
        assert_eq!(agent.model_text, "codex:strong");
        assert_eq!(
            agent.skills,
            Some(vec!["review".to_owned(), "notes".to_owned()])
        );
        assert_eq!(agent.mcp, ["github", "docs"]);
        assert_eq!(agent.instructions, "# Reviewer\n\nRead the diff.");
        assert!(agent.notes.is_empty(), "{:?}", agent.notes);
        let none = parse(
            "---\nname: a\ndescription: d\nskills: []\n---\n",
            Format::Termorcharness,
        )
        .unwrap();
        assert_eq!(none.skills, Some(Vec::new()), "an empty list: no skill");
        assert_eq!(none.model, ModelSpec::Inherit);
    }

    #[test]
    fn a_claude_code_agent_reads_as_claude_code_writes_it() {
        let text = "---\nname: tester\ndescription: Runs the tests\ntools: Read, Grep, Edit\n\
model: haiku\nmcpServers:\n  - github\n  - local: {command: x}\n---\nRun them.";
        let agent = parse(text, Format::ClaudeCode).unwrap();
        assert!(matches!(&agent.model, ModelSpec::Model { model, .. } if model == "haiku"));
        assert_eq!(agent.mcp, ["github"]);
        assert_eq!(agent.notes.len(), 1, "{:?}", agent.notes);
        assert!(agent.notes[0].contains("défini dans le fichier"));
        // `Edit`: it writes, as a worker only.
        assert!(agent.writes);
        // The same model, in termorcharness's format, must name its engine.
        let termorcharness = parse(
            "---\nname: tester\ndescription: d\nmodel: haiku\n---\n",
            Format::Termorcharness,
        )
        .unwrap();
        assert_eq!(termorcharness.model, ModelSpec::Inherit);
        assert!(termorcharness.notes[0].contains("moteur:modèle"));
        let bypass = parse(
            "---\nname: t\ndescription: d\npermissionMode: bypassPermissions\n---\n",
            Format::ClaudeCode,
        )
        .unwrap();
        assert!(bypass.writes && bypass.notes.is_empty());
        let write = parse(
            "---\nname: t\ndescription: d\naccess: write\n---\n",
            Format::Termorcharness,
        )
        .unwrap();
        assert!(write.writes && write.notes.is_empty());
        let read = parse(
            "---\nname: t\ndescription: d\naccess: read\n---\n",
            Format::Termorcharness,
        )
        .unwrap();
        assert!(!read.writes);
    }

    #[test]
    fn what_is_missing_or_too_long_says_why() {
        let err = |text: &str| parse(text, Format::Termorcharness).unwrap_err();
        assert!(err("no header").contains("première ligne"));
        assert!(err("---\ndescription: d\n---\n").contains("name manque"));
        assert!(err("---\nname: a\n---\n").contains("description manque"));
        assert!(err("---\nname: Reviewer\ndescription: d\n---\n").contains("invalide"));
        let long = format!("---\nname: a\ndescription: d\n---\n{}", "é".repeat(9000));
        let agent = parse(&long, Format::Termorcharness).unwrap();
        assert!(agent.instructions.len() <= INSTRUCTIONS_LIMIT);
        assert!(agent.notes[0].contains("coupée"));
        assert_eq!(Format::of(".claude/agents/a.md"), Format::ClaudeCode);
        assert_eq!(Format::of("app/.claude/agents/a.md"), Format::ClaudeCode);
        assert_eq!(
            Format::of(".termorcharness/agents/a.md"),
            Format::Termorcharness
        );
    }
}
