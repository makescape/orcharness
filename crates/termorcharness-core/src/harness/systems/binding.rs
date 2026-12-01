use super::{Manifest, Snapshot, SystemBinding};
use crate::flags::Flag;
use crate::harness::{Declaration, DeclarationKind, Harness, HarnessError, Task};
use crate::permissions::PermissionMode;
use serde_json::{json, Value};

pub struct BoundSystem {
    pub(in crate::harness) binding: SystemBinding,
    pub(in crate::harness) manifest: Manifest,
    pub(in crate::harness) snapshot: Snapshot,
    pub(in crate::harness) inherited_mode: Option<PermissionMode>,
}

impl BoundSystem {
    pub fn binding(&self) -> &SystemBinding {
        &self.binding
    }

    pub(crate) fn mode(&self, requested: PermissionMode) -> PermissionMode {
        requested
            .narrowest(self.manifest.max_mode.unwrap_or(PermissionMode::Auto))
            .narrowest(self.inherited_mode.unwrap_or(PermissionMode::Full))
    }

    pub(crate) fn declaration(&self) -> Declaration {
        Declaration {
            kind: DeclarationKind::System,
            name: self.binding.id.clone(),
            source: format!("systems/{}/system.json", self.binding.id),
            sha256: self.binding.digest.clone(),
            detail: format!("{} · {}", self.manifest.name, self.binding.version),
        }
    }

    pub(crate) fn instructions(&self) -> Option<&str> {
        self.snapshot.text(&self.manifest.orchestrator).ok()
    }

    pub(crate) fn rules(&self) -> Option<&str> {
        self.snapshot.text("rules.md").ok()
    }

    /// RETIRED(wp6): schedules are gone; kept while the task still reads it.
    pub(crate) fn schedule_drafts(&self) -> Option<&str> {
        self.snapshot.text("schedules.json").ok()
    }

    pub(crate) fn allows_agent(&self, name: Option<&str>) -> bool {
        self.manifest
            .delegation
            .agents
            .as_ref()
            .is_none_or(|agents| name.is_some_and(|name| agents.iter().any(|agent| agent == name)))
    }
}

impl Harness {
    pub fn bind_system(&self, id: &str) -> Result<BoundSystem, HarnessError> {
        let binding = self.inspect_system(id)?.binding;
        self.open_bound_system(binding)
    }

    pub(crate) fn open_bound_system(
        &self,
        binding: SystemBinding,
    ) -> Result<BoundSystem, HarnessError> {
        let snapshot = self.system_snapshot(&binding)?;
        let manifest = snapshot.manifest().map_err(HarnessError::System)?;
        // The review loop is retired: a package that requires it never binds (fail closed).
        if manifest
            .delegation
            .review
            .as_ref()
            .is_some_and(|review| review.required)
        {
            return Err(HarnessError::System(
                "Ce système exige la revue des missions, que ce harnais ne fournit plus.".into(),
            ));
        }
        for name in &manifest.requires {
            let flag =
                Flag::parse(name).map_err(|error| HarnessError::System(error.to_string()))?;
            if !self.config.flags.on(flag) {
                return Err(HarnessError::System(format!(
                    "Le système « {} » nécessite le flag {name}",
                    binding.id
                )));
            }
        }
        Ok(BoundSystem {
            binding,
            manifest,
            snapshot,
            inherited_mode: None,
        })
    }

    pub(crate) fn reopen_system(
        &self,
        task_id: &str,
        created: &Value,
    ) -> Result<Option<BoundSystem>, HarnessError> {
        let Some(binding) = journaled_binding(created)? else {
            return Ok(None);
        };
        self.check_system_active(Some(task_id), &binding)?;
        let mut system = self.open_bound_system(binding)?;
        if let Some(ceiling) = created["worker"]
            .get("systemMaxMode")
            .or_else(|| created.get("systemMaxMode"))
        {
            system.inherited_mode =
                Some(serde_json::from_value(ceiling.clone()).map_err(|error| {
                    HarnessError::System(format!("Plafond du travailleur invalide : {error}"))
                })?);
        } else if created["worker"].is_object() {
            system.inherited_mode = Some(
                serde_json::from_value(created["permissionMode"].clone()).map_err(|error| {
                    HarnessError::System(format!("Mode du travailleur invalide : {error}"))
                })?,
            );
        }
        Ok(Some(system))
    }

    pub(crate) fn system_wake_allowed(&self, created: &Value) -> Result<bool, HarnessError> {
        let Some(binding) = journaled_binding(created)? else {
            return Ok(true);
        };
        let system = self.open_bound_system(binding)?;
        Ok(system.manifest.wake != Some(false))
    }

    /// Reads the binding of an existing task before the host starts its thread.
    pub fn task_system_binding(&self, task: &str) -> Result<Option<SystemBinding>, HarnessError> {
        let events = self.journal.task_events(task)?;
        events
            .iter()
            .find(|event| event.kind == "task.created")
            .map(|event| journaled_binding(&event.payload))
            .transpose()
            .map(Option::flatten)
    }

    /// Marks bound tasks for readers after the catalog revocation commits.
    pub fn mark_revoked_system_tasks(&self, id: &str) -> Result<Vec<String>, HarnessError> {
        let mut tasks = Vec::new();
        for event in self.journal.kinds_since(0, &["task.created"])? {
            let Some(binding) = journaled_binding(&event.payload)? else {
                continue;
            };
            if binding.id == id {
                self.record_system_revoked(&event.task_id, &binding)?;
                tasks.push(event.task_id);
            }
        }
        Ok(tasks)
    }

    fn record_system_revoked(
        &self,
        task: &str,
        binding: &SystemBinding,
    ) -> Result<(), HarnessError> {
        let events = self.journal.task_events(task)?;
        if events.iter().any(|event| event.kind == "task.created")
            && !events.iter().any(|event| event.kind == "system.revoked")
        {
            self.record(task, None, "system.revoked", json!(binding))?;
        }
        Ok(())
    }

    /// A bound worker keeps its original ceiling and the coordinator can
    /// narrow it between turns, including when the worker is sent a direct message.
    pub(crate) fn system_mode(
        &self,
        task: &Task,
        requested: PermissionMode,
    ) -> Result<PermissionMode, HarnessError> {
        let Some(system) = &task.system else {
            return Ok(requested);
        };
        let mode = system.mode(requested);
        let Some(coordinator) = task.coordinator() else {
            return Ok(mode);
        };
        let events = self.journal.task_events(coordinator)?;
        if !events.iter().any(|event| event.kind == "task.created") {
            return Err(HarnessError::System(
                "Le coordinateur de cette mission est introuvable".into(),
            ));
        }
        Ok(mode.narrowest(super::super::resume::journaled_mode(&events)))
    }

    pub(crate) fn check_task_system(&self, task: &mut Task) -> Result<(), HarnessError> {
        if let Some(system) = &task.system {
            if let Err(error) = self.check_system_active(Some(&task.id), &system.binding) {
                task.mcp.take();
                task.system_ready = false;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(crate) fn check_system_active(
        &self,
        task: Option<&str>,
        system: &SystemBinding,
    ) -> Result<(), HarnessError> {
        if self.inspect_system(&system.id)?.revoked {
            if let Some(task) = task {
                self.record_system_revoked(task, system)?;
            }
            return Err(HarnessError::System(format!(
                "Le système « {} » a été révoqué",
                system.id
            )));
        }
        Ok(())
    }
}

fn journaled_binding(created: &Value) -> Result<Option<SystemBinding>, HarnessError> {
    created
        .get("system")
        .or_else(|| created["worker"].get("system"))
        .map(|value| {
            serde_json::from_value(value.clone()).map_err(|error| {
                HarnessError::System(format!("Liaison de système invalide : {error}"))
            })
        })
        .transpose()
}
