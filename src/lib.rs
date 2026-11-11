//! escape v2, harness: the CLI on top of the crates of the reference schema
//! (`docs/schema-escape-v2.png`). This library only re-exports them, under
//! their former module names; the bench lives in `escape-bench`.

pub use escape_core::{
    analysis, engine, flags, harness, image, permissions, secret_values, taint, usage,
};
pub use escape_engine_acp as acp;
pub use escape_engine_claude as claude;
pub use escape_engine_codex as codex;
pub use escape_git as git;
pub use escape_kernel as kernel;
pub use escape_mcp as mcp;
pub use escape_protocol as protocol;
pub use escape_sandbox as sandbox;
pub use escape_search as search;
pub use escape_store::{journal, redact, transcript};

pub use escape_bench::{engines as probe, usecase};

pub use escape_core::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
    VERSION,
};
