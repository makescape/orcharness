//! codeharness v2, harness: the CLI on top of the crates of the reference schema
//! in `docs/`. This library only re-exports them, under
//! their former module names; the bench lives in `codeharness-bench`.

pub use codeharness_core::{
    analysis, engine, flags, harness, image, permissions, refusal, secret_values, taint, usage,
};
pub use codeharness_engine_acp as acp;
pub use codeharness_engine_claude as claude;
pub use codeharness_engine_codex as codex;
pub use codeharness_git as git;
pub use codeharness_kernel as kernel;
pub use codeharness_mcp as mcp;
pub use codeharness_protocol as protocol;
pub use codeharness_sandbox as sandbox;
pub use codeharness_search as search;
pub use codeharness_store::{journal, redact, transcript};

pub use codeharness_bench::{engines as probe, usecase};

pub use codeharness_core::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
    VERSION,
};
