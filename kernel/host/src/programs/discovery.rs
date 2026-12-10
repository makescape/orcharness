//! Prefer the user's current CLI; keep the retained, validated release as a fallback. The
//! places are the engine crate's, shared with the CLI and the bench.
use std::path::PathBuf;

pub(crate) fn codex_on_machine() -> Vec<PathBuf> {
    orcharness_kernel_engine_codex::machine_programs()
}
