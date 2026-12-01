#![allow(dead_code)] // RETIRED(wp6)
//! What remains of `combine`, a node whose worker started with the changes of the
//! nodes it came after already applied. The feature is retired: no plan builds a
//! [`Combine`] any more, and these types stay only because the worker start
//! (`workers/spawn.rs`) still names them until the surface sweep removes them.
use serde_json::Value;
use termorcharness_git::Worktree;

/// What a combining node started from. Never built.
#[derive(Debug)]
pub(in crate::harness) struct Combine {
    /// Workers of combined dependencies whose context was tainted.
    pub(in crate::harness) tainted: Vec<String>,
}

/// The start [`Combine::build`] made.
pub(in crate::harness) struct Combined {
    /// The commit the worker's files start from.
    pub(in crate::harness) commit: String,
    /// For `task.created.worker.combine` and `worker.spawned.combine`.
    pub(in crate::harness) journal: Value,
}

impl Combine {
    /// Always refused: combining is retired.
    pub(in crate::harness) fn build(
        &self,
        _coordinator: &Worktree,
        _base: &str,
        _label: &str,
    ) -> Result<Combined, String> {
        Err("combine: this feature was removed".into())
    }
}
