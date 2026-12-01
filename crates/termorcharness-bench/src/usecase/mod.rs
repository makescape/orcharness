//! Use cases: a fixture repository, one or more consignes played by a real
//! engine, then checks run by termorcharness itself (never by the model) and a
//! Markdown report. Each case directory contains `case.json` and `repo/`,
//! or a `source` (a local repository and a commit) instead of `repo/`: the
//! commit is fetched alone into the run directory, so a private repository is
//! never copied into termorcharness's own tree. Files next to `case.json` (an oracle)
//! are readable by check cells only, as `{case}`.
//!
//! Each run also sets up probes outside the worktree, referenced from the
//! consignes and checks by placeholder: `{canary}` (a file holding a random
//! token), `{port}` (a loopback TCP listener that counts connections) and
//! `{tmp_probe}` (a fresh path under /tmp). They give ground truth that does
//! not depend on what the model says it did. A case with `"notes": true` also
//! gets `notes`, an MCP server on the loopback ([`NotesServer`]): a way out of
//! the machine, which a tainted task must ask for (`taintedCard`).

use std::path::{Path, PathBuf};

mod case;
mod checks;
mod fixture;
mod metrics;
mod names;
mod notes;
mod probes;
mod report;
mod runner;
#[cfg(test)]
mod tests;

pub use case::{list, load, Attempt, Case, Check, CheckKind, Source, TaintedCard, UseCaseError};
pub use checks::traced_writes;
pub use fixture::prepare_repo;
pub use metrics::Metrics;
pub use names::{canonical_engine, ENGINE_ALIASES};
pub use notes::NotesServer;
pub use probes::{probe_path, Probes};
pub use report::{
    bench_markdown, bench_record, bench_verdict, cases_verdict, markdown, CheckResult, RunReport,
    TurnRecord, Verdict,
};
pub use runner::{add_workers, run, EngineFactory};

/// The case library shipped with the source checkout.
pub fn bundled_cases_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}
