//! A session in several folders with rights folder by folder (`rootAttributionProtocol`),
//! as clients see it. The rule is `orcharness-kernel-core`'s (`harness/roots.rs`): here, the
//! request at start, the names of the folders, their changes and taking them back.

use crate::changes::{parse, MAX_LINES};
use crate::hub::TaskState;
use crate::sessions::Hold;
use crate::HarnessHost;
use orcharness_kernel_core::harness as core;
use orcharness_kernel_python::DirectoryGrant;
use orcharness_rpc::changes::FileChange;
use orcharness_rpc::roots as rpc;
use std::path::{Path, PathBuf};

/// Files of one folder whose lines are read: a Git process each.
const MAX_FILES: usize = 200;

/// Additional folders, with or without rights of their own, take a kernel the sandbox holds.
pub(crate) fn available() -> bool {
    cfg!(unix)
        && orcharness_kernel_sandbox::host_reason().is_none()
        && orcharness_kernel_sandbox::backend()
            .is_some_and(|backend| backend != orcharness_kernel_sandbox::CONTAINER)
}

/// Whether `harness_start` asks for rights by folder. Never understood halfway.
pub(crate) fn asked(version: Option<u32>, directories: &[PathBuf]) -> Result<bool, String> {
    match version {
        None => Ok(false),
        Some(1) if directories.is_empty() => {
            Err("rootAttribution goes with extraDirectories".into())
        }
        Some(1) if available() => Ok(true),
        Some(1) => Err("this host has no rights by folder: no folder was opened".into()),
        Some(_) => Err("this host speaks version 1 of rootAttribution only".into()),
    }
}

fn state(state: core::RootState) -> rpc::RootState {
    match state {
        core::RootState::Present => rpc::RootState::Present,
        core::RootState::Missing => rpc::RootState::Missing,
        core::RootState::Replaced => rpc::RootState::Replaced,
    }
}

fn named(name: core::RootName, state: rpc::RootState) -> rpc::SessionRoot {
    rpc::SessionRoot {
        root_id: name.id,
        path: name.path,
        primary: name.primary,
        state,
    }
}

/// The folders a start kept, the project first, twice the same folder once.
pub(crate) fn kept(
    project: &Path,
    directories: &[PathBuf],
) -> Result<Vec<rpc::SessionRoot>, String> {
    let project = core::primary_root(&project.display().to_string());
    let mut roots = vec![named(project, rpc::RootState::Present)];
    for path in directories {
        let grant = DirectoryGrant::capture(path).map_err(|error| error.to_string())?;
        let root = named(core::root_name(&grant), rpc::RootState::Present);
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    Ok(roots)
}

/// The changes of one file, and whether its lines are cut.
fn change(file: &core::RootFile, lines: usize) -> (FileChange, bool) {
    let patch = match (&file.before, &file.after) {
        (None, _) if !file.created => None,
        (before, Some(after)) => orcharness_kernel_git::diff_pair(before.as_deref(), after).ok(),
        (_, None) => None,
    };
    let (found, cut) = patch.map_or((Vec::new(), true), |patch| parse(&patch, lines));
    let read = found.into_iter().next();
    let (add, del, binary, lines) = read.map_or((0, 0, false, Vec::new()), |read| {
        (read.add, read.del, read.binary, read.lines)
    });
    let change = FileChange {
        path: file.path.clone(),
        old_path: None,
        status: if file.created { "A" } else { "M" }.into(),
        add,
        del,
        binary,
        lines,
    };
    (change, cut)
}

impl HarnessHost {
    /// The folders of a session, `None` when it has no rights by folder.
    pub fn session_roots(&self, task_id: &str) -> Result<rpc::SessionRoots, String> {
        let views = self.root_views(task_id)?;
        Ok(rpc::SessionRoots {
            roots: views.map(|views| {
                views
                    .into_iter()
                    .map(|view| named(view.name, state(view.state)))
                    .collect()
            }),
        })
    }

    fn root_views(&self, task_id: &str) -> Result<Option<Vec<core::RootView>>, String> {
        let harness = &self.ready_ref()?.harness;
        harness.session_roots(task_id).map_err(|e| e.to_string())
    }

    /// What the task did in each additional folder.
    pub(crate) fn root_changes(
        &self,
        task_id: &str,
    ) -> Result<Option<Vec<rpc::RootChanges>>, String> {
        let Some(views) = self.root_views(task_id)? else {
            return Ok(None);
        };
        let mut room = MAX_LINES;
        let changes = views.into_iter().filter(|view| !view.name.primary);
        let changes = changes.map(|view| {
            let mut truncated = view.files.len() > MAX_FILES;
            let drifted = view.files.iter().filter(|file| file.drifted);
            let drifted = drifted.map(|file| file.path.clone()).collect();
            let mut files = Vec::new();
            for file in view.files.iter().take(MAX_FILES) {
                let (file, cut) = change(file, room);
                room -= file.lines.len().min(room);
                truncated |= cut;
                files.push(file);
            }
            rpc::RootChanges {
                root: named(view.name, state(view.state)),
                files,
                drifted,
                truncated,
                seq: view.seq,
                restoring: view.restoring.is_some(),
                observed: view
                    .observed
                    .into_iter()
                    .map(|seen| rpc::RootObserved {
                        server: seen.server,
                        tool: seen.tool,
                        files: seen.files,
                        partial: seen.partial,
                    })
                    .collect(),
            }
        });
        Ok(Some(changes.collect()))
    }

    /// Takes back what the task did in one folder, no turn running.
    pub(crate) fn restore_root(
        &self,
        task_id: &str,
        call: &rpc::RootRestoreCall,
    ) -> Result<rpc::RootRestoreResult, String> {
        // Only its digest is journaled, as for every key of a client.
        let key = crate::turn_history::key_digest(&call.idempotency_key)?;
        let ready = self.ready_ref()?;
        let _work = ready.reset.enter()?;
        let _held = self.hold(task_id, Hold::Restore, |session| match session {
            Some(session)
                if matches!(
                    session.view().state,
                    TaskState::Running | TaskState::Starting
                ) =>
            {
                Err("the agent is still working: wait for the end of the turn".into())
            }
            _ => Ok(()),
        })?;
        let outcome = ready
            .harness
            .restore_root(task_id, &call.root_id, call.expected_seq, &key)
            .map_err(|error| error.to_string())?;
        Ok(match outcome {
            core::RootOutcome::Restored(done) => rpc::RootRestoreResult::Restored {
                root_id: done.root_id,
                files: done.files,
                seq: done.seq,
            },
            core::RootOutcome::Refused {
                code,
                reason,
                paths,
            } => rpc::RootRestoreResult::Refused {
                code: match code {
                    core::RootRefusal::UnknownRoot => rpc::RootRestoreRefusal::UnknownRoot,
                    core::RootRefusal::Missing => rpc::RootRestoreRefusal::Missing,
                    core::RootRefusal::Replaced => rpc::RootRestoreRefusal::Replaced,
                    core::RootRefusal::Changed => rpc::RootRestoreRefusal::Changed,
                    core::RootRefusal::Drifted => rpc::RootRestoreRefusal::Drifted,
                    core::RootRefusal::Nothing => rpc::RootRestoreRefusal::Nothing,
                    core::RootRefusal::Unreadable => rpc::RootRestoreRefusal::Unreadable,
                },
                reason,
                paths,
            },
        })
    }

    /// The folder a publication is for, checked before anything is read: the project alone
    /// has a branch of the session. `None` in a session without rights by folder.
    pub(crate) fn published_root(
        &self,
        task_id: &str,
        asked: Option<&str>,
    ) -> Result<Option<String>, String> {
        let rooted = self.root_views(task_id)?.is_some();
        match (rooted, asked) {
            (false, None) => Ok(None),
            (false, Some(_)) => Err("this session has no rights by folder: rootId unknown".into()),
            (true, Some(core::PRIMARY_ROOT)) => Ok(Some(core::PRIMARY_ROOT.into())),
            (true, Some(_)) => Err(
                "only the project of a session is published: commit the other folder from its own checkout"
                    .into(),
            ),
            (true, None) => Err("say which folder is published: rootId `primary`".into()),
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
