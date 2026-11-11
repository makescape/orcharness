//! Prefer the user's current CLI; keep the retained, validated release as a fallback.
use std::path::PathBuf;

pub(crate) fn codex_on_machine() -> Vec<PathBuf> {
    let path = escape_platform::shell_path::login_path();
    escape_platform::shell_path::find_all("codex", &path)
        .into_iter()
        .take(1)
        .chain(escape_engine_codex::standalone_program())
        .collect()
}
