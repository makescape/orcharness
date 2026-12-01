use super::{Harness, HarnessError, Task};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::path::Path;
use termorcharness_store::journal::Event;

const MAX_ENTRY: usize = 1024 * 1024;
const MAX_TOTAL: usize = 8 * MAX_ENTRY;
const MAX_FILE: usize = MAX_TOTAL + 4096;
const FILE: &str = "rlm-state.json";

#[derive(Default)]
pub(in crate::harness) struct State {
    committed: BTreeMap<String, Value>,
    staged: BTreeMap<String, Value>,
    checkpoint: Option<String>,
    epoch: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    version: u32,
    task: String,
    checkpoint: String,
    epoch: i64,
    values: BTreeMap<String, Value>,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn value_size(values: &BTreeMap<String, Value>) -> Result<usize, serde_json::Error> {
    Ok(serde_json::to_vec(values)?.len())
}

impl State {
    pub(in crate::harness) fn load_value(&self, params: &Value) -> Result<Value, String> {
        let name = params["name"]
            .as_str()
            .filter(|name| valid_name(name))
            .ok_or("invalid state name")?;
        self.staged
            .get(name)
            .or_else(|| self.committed.get(name))
            .cloned()
            .ok_or_else(|| "no saved value with that name".into())
    }

    pub(in crate::harness) fn stage(&mut self, params: &Value) -> Result<Value, String> {
        let name = params["name"]
            .as_str()
            .filter(|name| valid_name(name))
            .ok_or("invalid state name")?;
        let value = params.get("value").ok_or("missing state value")?;
        if serde_json::to_vec(value).map_err(|e| e.to_string())?.len() > MAX_ENTRY {
            return Err("saved values are limited to 1 MiB each".into());
        }
        let mut proposed = self.committed.clone();
        proposed.extend(self.staged.clone());
        proposed.insert(name.into(), value.clone());
        if value_size(&proposed).map_err(|e| e.to_string())? > MAX_TOTAL {
            return Err("saved data is limited to 8 MiB per session".into());
        }
        self.staged.insert(name.into(), value.clone());
        Ok(json!({"staged": name}))
    }

    fn save(&mut self, scratch: &Path, task: &str, checkpoint: &str) -> io::Result<()> {
        if self.staged.is_empty()
            && (self.committed.is_empty() || self.checkpoint.as_deref() == Some(checkpoint))
        {
            return Ok(());
        }
        let mut values = self.committed.clone();
        values.append(&mut self.staged);
        let snapshot = Snapshot {
            version: 1,
            task: task.into(),
            checkpoint: checkpoint.into(),
            epoch: self.epoch,
            values,
        };
        let buffer = serde_json::to_vec(&snapshot)?;
        if buffer.len() > MAX_FILE {
            return Err(io::Error::other("état Python trop grand"));
        }
        // Both names are in the private, host-owned task scratch. Persist replaces
        // the destination atomically, retaining the previous file on failure.
        let mut temporary = tempfile::NamedTempFile::new_in(scratch)?;
        temporary.write_all(&buffer)?;
        temporary.as_file().sync_all()?;
        temporary.persist(scratch.join(FILE))?;
        self.committed = snapshot.values;
        self.checkpoint = Some(checkpoint.into());
        Ok(())
    }

    fn load(scratch: &Path, task: &str, checkpoint: &str, epoch: i64) -> io::Result<Self> {
        let file = match std::fs::File::open(scratch.join(FILE)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    epoch,
                    ..Self::default()
                })
            }
            Err(error) => return Err(error),
        };
        let mut bytes = Vec::new();
        file.take((MAX_FILE + 1) as u64).read_to_end(&mut bytes)?;
        if bytes.len() > MAX_FILE {
            return Err(io::Error::other("état Python trop grand"));
        }
        let snapshot: Snapshot = serde_json::from_slice(&bytes)?;
        if snapshot.version != 1 || snapshot.task != task {
            return Err(io::Error::other(
                "état Python de version ou de session inattendue",
            ));
        }
        if snapshot.checkpoint != checkpoint || snapshot.epoch != epoch {
            return Ok(Self {
                epoch,
                ..Self::default()
            });
        }
        if value_size(&snapshot.values)? > MAX_TOTAL
            || snapshot.values.iter().any(|(name, value)| {
                !valid_name(name)
                    || serde_json::to_vec(value).map_or(true, |bytes| bytes.len() > MAX_ENTRY)
            })
        {
            return Err(io::Error::other("état Python invalide"));
        }
        Ok(Self {
            committed: snapshot.values,
            checkpoint: Some(checkpoint.into()),
            staged: Default::default(),
            epoch,
        })
    }
}

impl Harness {
    pub(in crate::harness) fn recover_rlm_state(
        &self,
        task: &mut Task,
        events: &[Event],
    ) -> Result<Option<String>, HarnessError> {
        if !self.rlm_state_enabled() {
            return Ok(None);
        }
        let epoch = events
            .iter()
            .rev()
            .find(|e| matches!(e.kind.as_str(), "checkpoint.restored" | "task.rebased"))
            .map_or(0, |event| event.seq);
        task.rlm.state.epoch = epoch;
        let checkpoint = events.iter().rev().find(|e| {
            matches!(
                e.kind.as_str(),
                "turn.finished" | "checkpoint.restored" | "task.rebased"
            )
        });
        let Some(checkpoint) = checkpoint
            .filter(|e| e.kind == "turn.finished")
            .and_then(|e| e.payload["checkpoint"].as_str())
        else {
            return Ok(None);
        };
        match State::load(&task.scratch, &task.id, checkpoint, epoch) {
            Ok(state) => {
                if !state.committed.is_empty() {
                    let matches = task
                        .worktree
                        .snapshot(&task.scratch.join("rlm-state.index"))
                        .and_then(|tree| task.worktree.diff(checkpoint, &tree))
                        .is_ok_and(|changes| changes.is_empty());
                    if !matches {
                        self.record(&task.id, None, "kernel.state_unavailable", json!({"reason": "the worktree could not be verified against the saved checkpoint"}))?;
                        return Ok(Some("Saved Python data is unavailable because the worktree could not be verified against its checkpoint.".into()));
                    }
                }
                task.rlm.state = state;
            }
            Err(_) => {
                self.record(
                    &task.id,
                    None,
                    "kernel.state_unavailable",
                    json!({"reason": "saved state is unreadable or invalid"}),
                )?;
                return Ok(Some(
                    "Saved Python data is unavailable because its file is unreadable or invalid."
                        .into(),
                ));
            }
        }
        let names: Vec<_> = task.rlm.state.committed.keys().cloned().collect();
        Ok((!names.is_empty()).then(|| {
            format!(
                "Saved Python data available with termorcharness.state.load(name): {}.",
                names.join(", ")
            )
        }))
    }

    pub(in crate::harness) fn finish_rlm_state(
        &self,
        task: &mut Task,
        checkpoint: &str,
    ) -> Result<(), HarnessError> {
        let had_staged = !task.rlm.state.staged.is_empty();
        if had_staged && !task.taint.sources().is_empty() {
            self.discard_staged_rlm_state(task);
            self.record(
                &task.id,
                Some(task.turn),
                "kernel.state_unavailable",
                json!({"reason": "session became tainted before the checkpoint"}),
            )?;
            return Ok(());
        }
        match task.rlm.state.save(&task.scratch, &task.id, checkpoint) {
            Ok(()) if had_staged => {
                let names: Vec<_> = task.rlm.state.committed.keys().collect();
                self.record(
                    &task.id,
                    Some(task.turn),
                    "kernel.state_saved",
                    json!({"checkpoint": checkpoint, "names": names}),
                )?;
            }
            Err(_) => {
                self.record(
                    &task.id,
                    Some(task.turn),
                    "kernel.state_unavailable",
                    json!({"reason": "could not save state at checkpoint"}),
                )?;
            }
            _ => {}
        }
        Ok(())
    }

    pub(in crate::harness) fn discard_staged_rlm_state(&self, task: &mut Task) {
        task.rlm.state.staged.clear();
    }

    pub(in crate::harness) fn invalidate_rlm_state(
        &self,
        task: &mut Task,
        epoch: i64,
    ) -> Result<(), HarnessError> {
        task.rlm.state = State {
            epoch,
            ..State::default()
        };
        match std::fs::remove_file(task.scratch.join(FILE)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => self
                .record(
                    &task.id,
                    None,
                    "kernel.state_unavailable",
                    json!({"reason": "obsolete state could not be removed"}),
                )
                .map(drop),
        }
    }
}
