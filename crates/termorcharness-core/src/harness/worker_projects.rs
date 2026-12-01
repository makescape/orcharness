//! RETIRED(wp6): cross-project workers are deleted. These inert items keep the
//! callers in other packages compiling until WP6 removes them; every grant is refused.
#![allow(dead_code)] // RETIRED(wp6)
use super::{Harness, HarnessError};
use crate::permissions::PermissionMode;
use serde::Serialize;
use std::path::{Path, PathBuf};

const RETIRED: &str = "Les travailleurs inter-projets ont été retirés";

/// The project a worker's `task.created` names, from a journal written before the cut.
pub(super) fn project_id(worker: &serde_json::Value) -> Option<String> {
    worker["project"]["id"].as_str().map(str::to_owned)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerProject {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub mode: PermissionMode,
}

impl Harness {
    /// A task without a project keeps `requested`; one created as a cross-project
    /// worker is refused.
    pub(super) fn worker_project_mode(
        &self,
        task: &super::Task,
        requested: PermissionMode,
    ) -> Result<PermissionMode, HarnessError> {
        match task.worker_project {
            None => Ok(requested),
            Some(_) => Err(HarnessError::System(RETIRED.into())),
        }
    }

    pub fn worker_projects(&self) -> Result<Vec<WorkerProject>, HarnessError> {
        Err(HarnessError::System(RETIRED.into()))
    }

    pub fn allow_worker_project(
        &self,
        _path: &Path,
        _mode: PermissionMode,
    ) -> Result<WorkerProject, HarnessError> {
        Err(HarnessError::System(RETIRED.into()))
    }

    pub fn revoke_worker_project(&self, _id: &str) -> Result<(), HarnessError> {
        Err(HarnessError::System(RETIRED.into()))
    }
}
