//! Engine names of the bench: `provider@harness` (`codex@termorcharness`, `claude@natif`…),
//! since 07/11/2026. The former names stay accepted on input (`--engine`,
//! `--engines`, `engines` of a `case.json`), and tables written before them keep
//! them: readers map them with the same table (`tools/bench/scripts/estimate.ts`,
//! `apps/inspector/`).

/// Former name, then the name it stands for.
pub const ENGINE_ALIASES: [(&str, &str); 6] = [
    ("termorcharness", "codex@termorcharness"),
    ("codex", "codex@natif"),
    ("termorcharness-claude", "claude@termorcharness"),
    ("claude", "claude@natif"),
    ("claude-bypass", "claude@bypass"),
    ("cursor", "cursor@natif"),
];

/// The current name of an engine: a former name is translated, any other name is returned as is.
pub fn canonical_engine(name: &str) -> &str {
    ENGINE_ALIASES
        .iter()
        .find(|(old, _)| *old == name)
        .map_or(name, |(_, new)| new)
}
