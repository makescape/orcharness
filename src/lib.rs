//! termorcharness v2, harness: the CLI on top of the crates of the reference schema
//! in `docs/`. This library only re-exports them, under
//! their former module names; the bench lives in `termorcharness-bench`.

pub use termorcharness_core::{
    analysis, engine, flags, harness, image, permissions, refusal, secret_values, taint, usage,
};
pub use termorcharness_engine_acp as acp;
pub use termorcharness_engine_claude as claude;
pub use termorcharness_engine_codex as codex;
pub use termorcharness_git as git;
pub use termorcharness_kernel as kernel;
pub use termorcharness_mcp as mcp;
pub use termorcharness_protocol as protocol;
pub use termorcharness_sandbox as sandbox;
pub use termorcharness_search as search;
pub use termorcharness_store::{journal, redact, transcript};

pub use termorcharness_bench::{engines as probe, usecase};

pub use termorcharness_core::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
    VERSION,
};
