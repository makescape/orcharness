//! Explicit machine-local grants for cross-project workers.
use super::{placement, Harness, HarnessError};
use crate::{flags::Flag, permissions::PermissionMode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const FILE: &str = "worker-projects.json";
const MAX_BYTES: u64 = 256 * 1024;
const MAX_PROJECTS: usize = 32;
static EDIT: Mutex<()> = Mutex::new(());

#[cfg(feature = "orchestration")]
pub(super) fn lock_worker_projects() -> std::sync::MutexGuard<'static, ()> {
    EDIT.lock().unwrap_or_else(|error| error.into_inner())
}

pub(super) fn project_id(worker: &serde_json::Value) -> Option<String> {
    worker["project"]["id"].as_str().map(str::to_owned)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WorkerProject {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    common_dir: PathBuf,
    pub(super) directory_identity: String,
    pub mode: PermissionMode,
}

impl Harness {
    pub(super) fn worker_project_mode(
        &self,
        task: &super::Task,
        requested: PermissionMode,
    ) -> Result<PermissionMode, HarnessError> {
        let Some(id) = &task.worker_project else {
            return Ok(requested);
        };
        let events = self.journal.task_events(&task.id)?;
        let Some(created) = events.iter().find(|event| event.kind == "task.created") else {
            return Ok(requested);
        };
        let grant = self.resolve_worker_project(id)?;
        let original =
            serde_json::from_value::<PermissionMode>(created.payload["permissionMode"].clone())
                .map_err(|error| HarnessError::System(error.to_string()))?;
        let coordinator = task.coordinator().expect("worker checked above");
        let coordinator = self.journal.task_events(coordinator)?;
        if !coordinator.iter().any(|event| event.kind == "task.created") {
            return Err(HarnessError::System("Coordinateur introuvable".into()));
        }
        Ok(requested
            .narrowest(grant.mode)
            .narrowest(original)
            .narrowest(super::resume::journaled_mode(&coordinator)))
    }

    pub fn worker_projects(&self) -> Result<Vec<WorkerProject>, HarnessError> {
        if !self.config.flags.on(Flag::CrossProjectWorkers) {
            return Err(HarnessError::System(
                "orchestration.cross-project est coupé".into(),
            ));
        }
        let file = match std::fs::File::open(self.config.data_dir.join(FILE)) {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        file.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(HarnessError::System(
                "Catalogue de projets trop volumineux".into(),
            ));
        }
        let entries: Vec<WorkerProject> = serde_json::from_slice(&bytes)
            .map_err(|error| HarnessError::System(format!("{FILE} : {error}")))?;
        if entries.len() > MAX_PROJECTS {
            return Err(HarnessError::System("Trop de projets autorisés".into()));
        }
        Ok(entries)
    }

    pub fn allow_worker_project(
        &self,
        path: &Path,
        mode: PermissionMode,
    ) -> Result<WorkerProject, HarnessError> {
        if mode == PermissionMode::Full {
            return Err(HarnessError::System(
                "Le mode Accès complet est interdit pour un projet de travailleur".into(),
            ));
        }
        let _edit = EDIT.lock().unwrap_or_else(|error| error.into_inner());
        let mut entries = self.worker_projects()?;
        let path = termorcharness_platform::canonicalize(path)?;
        let first = self.worker_project_repository(&path)?;
        let path = termorcharness_git::repository_root(&path)?;
        let common_dir = self.worker_project_repository(&path)?;
        if first != common_dir {
            return Err(HarnessError::System(
                "Le dépôt a changé pendant sa sélection".into(),
            ));
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| HarnessError::System("Nom de projet invalide".into()))?
            .to_owned();
        let mut digest = Sha256::new();
        let directory_identity = termorcharness_platform::directory_identity(&common_dir)?;
        digest.update(path.as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(common_dir.as_os_str().as_encoded_bytes());
        digest.update([0]);
        digest.update(directory_identity.as_bytes());
        let id = format!("project-{:x}", digest.finalize());
        let grant = WorkerProject {
            id,
            name,
            path,
            common_dir,
            directory_identity,
            mode,
        };
        entries.retain(|entry| entry.id != grant.id);
        if entries.len() == MAX_PROJECTS {
            return Err(HarnessError::System("Trop de projets autorisés".into()));
        }
        entries.push(grant.clone());
        self.write_worker_projects(&entries)?;
        Ok(grant)
    }

    pub fn revoke_worker_project(&self, id: &str) -> Result<(), HarnessError> {
        let _edit = EDIT.lock().unwrap_or_else(|error| error.into_inner());
        let mut entries = self.worker_projects()?;
        let previous = entries.len();
        entries.retain(|entry| entry.id != id);
        if entries.len() != previous {
            self.write_worker_projects(&entries)?;
        }
        Ok(())
    }

    fn write_worker_projects(&self, entries: &[WorkerProject]) -> Result<(), HarnessError> {
        let mut file = tempfile::NamedTempFile::new_in(&self.config.data_dir)?;
        let bytes =
            serde_json::to_vec(entries).map_err(|error| HarnessError::System(error.to_string()))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(HarnessError::System(
                "Catalogue de projets trop volumineux".into(),
            ));
        }
        file.write_all(&bytes)?;
        file.as_file().sync_all()?;
        file.persist(self.config.data_dir.join(FILE))
            .map_err(|error| error.error)?;
        Ok(())
    }

    fn worker_project_repository(&self, path: &Path) -> Result<PathBuf, HarnessError> {
        if !path.is_dir()
            || termorcharness_platform::canonicalize(path)? != path
            || placement::placement(&self.config.data_dir, path).map_err(HarnessError::System)?
                != placement::Placement::Worktree
        {
            return Err(HarnessError::System("Projet Git indisponible".into()));
        }
        let common = termorcharness_git::common_dir(path)?;
        if super::written_by_a_task(&self.config.data_dir, &common).is_some() {
            return Err(HarnessError::System(
                "Le dépôt appartient à une tâche".into(),
            ));
        }
        Ok(common)
    }

    pub(super) fn resolve_worker_project(&self, id: &str) -> Result<WorkerProject, HarnessError> {
        let grant = self
            .worker_projects()?
            .into_iter()
            .find(|entry| entry.id == id)
            .ok_or_else(|| HarnessError::System("Projet non autorisé".into()))?;
        if grant.mode == PermissionMode::Full {
            return Err(HarnessError::System("Mode de projet non autorisé".into()));
        }
        if self.worker_project_repository(&grant.path)? != grant.common_dir
            || termorcharness_platform::directory_identity(&grant.common_dir)?
                != grant.directory_identity
        {
            return Err(HarnessError::System("Le dépôt autorisé a changé".into()));
        }
        if termorcharness_git::repository_root(&grant.path)? != grant.path {
            return Err(HarnessError::System(
                "La racine du dépôt autorisé a changé".into(),
            ));
        }
        Ok(grant)
    }
}
