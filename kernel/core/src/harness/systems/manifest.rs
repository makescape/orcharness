//! The manifest of a declarative orchestration package: its agents, their delegation, review
//! and memory rules, validated whole before the package is imported.
use super::Snapshot;
use crate::engine_tools::{MAX_RUNNING_WORKERS, MAX_WORKERS};
use crate::flags::Flag;
use crate::harness::declared_agents::validate_system_agent;
use crate::harness::skills::frontmatter;
use crate::permissions::PermissionMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Manifest describing the instructions, declarations and limits of an orchestration system package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// Manifest schema version required by the package validator.
    pub schema_version: u32,
    /// Stable lowercase system identifier used in the catalog.
    pub id: String,
    /// Version label declared by the package.
    pub version: String,
    /// Human-readable system name.
    pub name: String,
    /// Required entry point for the coordinator's instructions, `orchestrator.md`.
    pub orchestrator: String,
    /// Names of agent declarations supplied by the package.
    #[serde(default)]
    pub agents: Vec<String>,
    /// Names of skills supplied by the package.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Worker and review limits supplied by the package.
    #[serde(default)]
    pub delegation: Delegation,
    /// Highest permission mode a task bound to this system may use.
    pub max_mode: Option<PermissionMode>,
    /// Whether the package allows job completion to wake a task.
    pub wake: Option<bool>,
    /// Optional MCP server the package declares for its memory tools.
    pub memory: Option<Memory>,
    /// Feature flag names that must be enabled to use the system.
    #[serde(default)]
    pub requires: Vec<String>,
}

/// Additional constraints on workers created by a bound system task.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delegation {
    /// Optional subset of the package's agents that may be delegated to.
    pub agents: Option<Vec<String>>,
    /// Ceiling on the total workers in a task under this system.
    pub max_workers: Option<usize>,
    /// Ceiling on workers admitted concurrently.
    pub max_running: Option<usize>,
    /// Optional review requirements for the system's work.
    pub review: Option<Review>,
}

/// Review settings declared by the system package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Review {
    /// Whether the package requires review.
    pub required: bool,
    /// Maximum allowed review rounds.
    pub max_rounds: usize,
}

/// MCP configuration reference for the system's memory service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Memory {
    /// Name of the package's MCP server providing the memory service.
    pub mcp_server: String,
}

impl Manifest {
    pub(super) fn read(snapshot: &Snapshot) -> Result<Self, String> {
        let manifest: Self = serde_json::from_str(snapshot.text("system.json")?)
            .map_err(|error| format!("system.json: {error}"))?;
        if manifest.schema_version != 1 {
            return Err("system.json: schemaVersion must be 1".into());
        }
        if !slug(&manifest.id)
            || !label(&manifest.version, 64)
            || !label(&manifest.name, 128)
            || manifest.orchestrator != "orchestrator.md"
        {
            return Err("system.json: invalid id, version, name or orchestrator".into());
        }
        if manifest.max_mode == Some(PermissionMode::Full) {
            return Err("system.json: maxMode must be plan or auto".into());
        }
        if manifest
            .delegation
            .max_workers
            .is_some_and(|limit| limit > MAX_WORKERS)
            || manifest
                .delegation
                .max_running
                .is_some_and(|limit| limit > MAX_RUNNING_WORKERS)
        {
            return Err("system.json: delegation ceiling too high".into());
        }
        if manifest
            .delegation
            .review
            .as_ref()
            .is_some_and(|review| review.max_rounds == 0)
        {
            return Err("system.json: maxRounds must be positive".into());
        }

        let agents = names(&manifest.agents, "agents")?;
        names(&manifest.skills, "skills")?;
        if let Some(allowed) = &manifest.delegation.agents {
            if !names(allowed, "delegation.agents")?.is_subset(&agents) {
                return Err(
                    "system.json: delegation.agents must reference the system's agents".into(),
                );
            }
        }
        for flag in &manifest.requires {
            Flag::parse(flag).map_err(|error| format!("system.json: {error}"))?;
        }
        if snapshot.text(&manifest.orchestrator)?.trim().is_empty() {
            return Err("orchestrator.md: no instructions".into());
        }
        for agent in &manifest.agents {
            let path = format!("agents/{agent}.md");
            validate_system_agent(snapshot.text(&path)?, agent)
                .map_err(|error| format!("{path}: {error}"))?;
        }
        for skill in &manifest.skills {
            let path = format!("skills/{skill}/SKILL.md");
            frontmatter::parse(snapshot.text(&path)?, skill)
                .map_err(|error| format!("{path}: {error}"))?;
        }
        if snapshot.contains("rules.md") {
            snapshot.text("rules.md")?;
        }
        // A `schedules.json` of a digest-pinned package is accepted and ignored:
        // schedules are retired, and refusing it would break the pinned digest.
        let mcp = if snapshot.contains("mcp.json") {
            crate::harness::mcp_servers::parse_system(snapshot.text("mcp.json")?)?
        } else {
            Default::default()
        };
        if manifest
            .memory
            .as_ref()
            .is_some_and(|memory| !mcp.contains_key(&memory.mcp_server))
        {
            return Err("system.json: memory.mcpServer is missing from mcp.json".into());
        }
        Ok(manifest)
    }
}

pub(super) fn slug(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|character: char| character.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        && crate::permissions::validate_relative_path(name).is_ok()
}

fn label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}

fn names<'a>(items: &'a [String], field: &str) -> Result<BTreeSet<&'a str>, String> {
    let mut names = BTreeSet::new();
    for item in items {
        if !slug(item) || !names.insert(item.as_str()) {
            return Err(format!("system.json: invalid or repeated name in {field}"));
        }
    }
    Ok(names)
}
