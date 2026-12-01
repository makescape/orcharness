//! `engine-fallbacks.json`: for an instance of this machine, the ordered instances it may
//! fall back to when its quota is exhausted. Read again before every dispatch, so a change
//! applies without a restart. An empty list is an explicit refusal: that instance never
//! falls back. A file that does not read is no policy at all, never half of one.
use crate::providers::InstanceId;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// Name of the file in the data directory of the machine.
pub const POLICY_FILE: &str = "engine-fallbacks.json";
/// Most fallbacks one instance may list: each one may cost a read of its usage.
pub const MAX_FALLBACKS: usize = 8;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PolicyFile {
    fallbacks: BTreeMap<String, Vec<String>>,
}

/// The policy as it applies: an instance absent from it is never touched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Policy {
    lists: BTreeMap<InstanceId, Vec<InstanceId>>,
}

impl Policy {
    /// What the policy says of `instance`: `None` nothing, `Some([])` an explicit refusal.
    pub fn fallbacks_of(&self, instance: &InstanceId) -> Option<&[InstanceId]> {
        self.lists.get(instance).map(Vec::as_slice)
    }

    /// The policy as its file writes it: instance, then its fallbacks in order.
    pub fn document(&self) -> BTreeMap<String, Vec<String>> {
        self.lists
            .iter()
            .map(|(from, to)| {
                (
                    from.to_string(),
                    to.iter().map(ToString::to_string).collect(),
                )
            })
            .collect()
    }

    #[cfg(test)]
    pub fn of(lists: &[(&str, &[&str])]) -> Self {
        let id = |s: &str| InstanceId::parse(s).unwrap();
        Self {
            lists: lists
                .iter()
                .map(|(from, to)| (id(from), to.iter().map(|t| id(t)).collect()))
                .collect(),
        }
    }
}

/// The file as read now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyRead {
    /// No file: no instance falls back.
    Absent,
    Policy(Policy),
    /// Why it was not applied; the feature is off meanwhile.
    Unreadable(String),
}

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(POLICY_FILE)
}

pub fn read(data_dir: &Path) -> PolicyRead {
    let file = path(data_dir);
    match std::fs::read(&file) {
        Ok(data) => match parse(&data) {
            Ok(policy) => PolicyRead::Policy(policy),
            Err(reason) => unreadable(&file, &reason),
        },
        Err(e) if e.kind() == ErrorKind::NotFound => PolicyRead::Absent,
        Err(e) => unreadable(&file, &e.to_string()),
    }
}

fn unreadable(file: &Path, reason: &str) -> PolicyRead {
    PolicyRead::Unreadable(format!(
        "{} illisible ({reason}) : aucune bascule de quota n'est appliquée",
        file.display()
    ))
}

/// Whole or not at all. Ids must be instance ids; an instance may not list itself nor
/// the same fallback twice. Whether an id exists on this machine is checked at each
/// dispatch: an instance removed since is skipped with its reason, the rest still holds.
/// A cycle (`a` → `b` → `a`) is allowed: one switch per dispatch at most, onto an
/// instance whose usage was just read as open, so it never turns round.
pub fn parse(data: &[u8]) -> Result<Policy, String> {
    let file: PolicyFile = serde_json::from_slice(data).map_err(|e| e.to_string())?;
    let mut lists = BTreeMap::new();
    for (from, to) in file.fallbacks {
        let from_id = InstanceId::parse(&from)?;
        if to.len() > MAX_FALLBACKS {
            return Err(format!(
                "{from} : au plus {MAX_FALLBACKS} instances de secours, pas {}",
                to.len()
            ));
        }
        let mut targets: Vec<InstanceId> = Vec::with_capacity(to.len());
        for target in &to {
            let target = InstanceId::parse(target)?;
            if target == from_id {
                return Err(format!("{from} ne peut pas se secourir lui-même"));
            }
            if targets.contains(&target) {
                return Err(format!("{from} liste {target} deux fois"));
            }
            targets.push(target);
        }
        lists.insert(from_id, targets);
    }
    Ok(Policy { lists })
}

/// What a window reads of the policy: the file, whether it applies, and its lists.
pub fn view(data_dir: &Path) -> termorcharness_rpc::modules::QuotaFallbacks {
    use termorcharness_rpc::modules::FileState;
    let (state, reason, fallbacks) = match read(data_dir) {
        PolicyRead::Absent => (FileState::Absent, None, BTreeMap::new()),
        PolicyRead::Policy(policy) => (FileState::Ready, None, policy.document()),
        PolicyRead::Unreadable(reason) => (FileState::Refused, Some(reason), BTreeMap::new()),
    };
    termorcharness_rpc::modules::QuotaFallbacks {
        file: path(data_dir).display().to_string(),
        state,
        reason,
        fallbacks,
        max_fallbacks: MAX_FALLBACKS,
    }
}

/// Replaces the policy with `fallbacks`, checked whole by [`parse`] first: what the
/// file holds afterwards is what the next dispatch reads. A file that did not read is
/// kept beside the new one.
pub fn save(data_dir: &Path, fallbacks: &BTreeMap<String, Vec<String>>) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(&serde_json::json!({ "fallbacks": fallbacks }))
        .map_err(|e| e.to_string())?;
    parse(&body)?;
    let readable = !matches!(read(data_dir), PolicyRead::Unreadable(_));
    crate::modules::replace(&path(data_dir), &body, readable)
}
