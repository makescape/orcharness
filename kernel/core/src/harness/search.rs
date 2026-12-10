//! `orcharness.grep` (host method `search.grep`, read-only): the request is
//! checked, the task's worktree is searched, and the journal keeps a summary
//! (counts, engine, index state) rather than the matching lines.
use orcharness_kernel_search::{GrepRequest, WorktreeSearch};
use serde_json::Value;

/// Reply for the kernel, and its summary for the journal.
pub(super) fn grep(search: &WorktreeSearch, params: &Value) -> Result<(Value, Value), String> {
    let request = GrepRequest::from_json(params).map_err(|e| e.to_string())?;
    let reply = search.grep(&request).map_err(|e| e.to_string())?;
    let value = serde_json::to_value(&reply).map_err(|e| e.to_string())?;
    Ok((value, reply.summary()))
}
