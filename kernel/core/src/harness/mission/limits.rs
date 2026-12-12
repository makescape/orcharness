//! Admission is bounded by the operator's settings and the bound system.
//! Neither changes in response to a model's plan or worker report.
use super::{valid_label, Harness, MissionExecutor};
use crate::harness::systems::{BoundSystem, SystemBinding};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::Path;

/// Project limits supplied by the operator, before any system restrictions.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct MissionLimits {
    /// Maximum number of nodes in a proposed graph.
    pub max_nodes: usize,
    /// Number of workers that may occupy a slot simultaneously.
    pub max_running: usize,
    /// Total starts, including replacements across revisions.
    pub max_sessions: usize,
    /// Maximum active seconds for a node, including corrections.
    pub max_node_seconds: u64,
    /// Host-resolved engine for a task with no explicit engine.
    pub default_engine: Option<String>,
    /// Concurrent slots by canonical engine name. An empty map shares the worker pool.
    pub engine_slots: BTreeMap<String, usize>,
}

impl Default for MissionLimits {
    fn default() -> Self {
        Self {
            max_nodes: 8,
            max_running: 4,
            max_sessions: 16,
            max_node_seconds: 45 * 60,
            default_engine: None,
            engine_slots: BTreeMap::new(),
        }
    }
}

impl MissionLimits {
    pub(super) fn for_project(
        executor: Option<&dyn MissionExecutor>,
        repo: &Path,
        system: Option<&BoundSystem>,
    ) -> Result<Self, String> {
        let mut limits = executor
            .map(|backend| backend.limits(repo))
            .transpose()?
            .unwrap_or_default();
        if let Some(system) = system {
            let delegation = &system.manifest.delegation;
            if let Some(workers) = delegation.max_workers {
                limits.max_nodes = limits.max_nodes.min(workers);
                limits.max_sessions = limits.max_sessions.min(workers);
            }
            if let Some(running) = delegation.max_running {
                limits.max_running = limits.max_running.min(running);
            }
        }
        if limits.max_nodes == 0
            || limits.max_sessions == 0
            || limits.max_running == 0
            || limits.max_node_seconds == 0
            || limits
                .engine_slots
                .iter()
                .any(|(name, slots)| !valid_label(name, 64) || *slots == 0)
            || limits
                .default_engine
                .as_ref()
                .is_some_and(|name| !valid_label(name, 64))
        {
            return Err("mission delegation is disabled or its limits are invalid".into());
        }
        Ok(limits)
    }

    pub(super) fn from_plan(plan: &Value) -> Result<Self, String> {
        serde_json::from_value(plan["limits"].clone())
            .map_err(|_| "the revision has no pinned mission limits".into())
    }

    pub(super) fn check_tasks(
        &self,
        tasks: &[Value],
        system: Option<&BoundSystem>,
    ) -> Result<(), String> {
        if tasks.len() > self.max_nodes {
            return Err("mission has too many nodes".into());
        }
        for task in tasks {
            if system.is_some_and(|system| !system.allows_agent(task["agent"].as_str())) {
                return Err("mission worker is outside the system agent allowlist".into());
            }
            if !self.engine_slots.is_empty()
                && self
                    .engine(task)
                    .is_none_or(|engine| !self.engine_slots.contains_key(engine))
            {
                return Err("mission worker has no approved engine slot".into());
            }
        }
        Ok(())
    }

    pub(super) fn engine<'a>(&'a self, task: &'a Value) -> Option<&'a str> {
        task["engine"].as_str().or(self.default_engine.as_deref())
    }
}

impl Harness {
    pub(super) fn mission_system(&self, plan: &Value) -> Result<Option<BoundSystem>, String> {
        let binding: Option<SystemBinding> = serde_json::from_value(plan["system"].clone())
            .map_err(|_| "invalid approved system binding")?;
        binding
            .map(|binding| self.open_bound_system(binding).map_err(|e| e.to_string()))
            .transpose()
    }
}
