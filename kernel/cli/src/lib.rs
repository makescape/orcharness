//! orcharness v2, harness: the CLI on top of the crates of the reference schema
//! in `docs/`. This library only re-exports them, under
//! their former module names; the bench lives in `orcharness-kernel-bench`.

pub use orcharness_kernel_core::{
    analysis, audit, engine, flags, harness, image, org_policy, permissions, refusal,
    secret_values, taint, usage,
};
pub use orcharness_kernel_engine_acp as acp;
pub use orcharness_kernel_engine_claude as claude;
pub use orcharness_kernel_engine_codex as codex;
pub use orcharness_kernel_frames as protocol;
pub use orcharness_kernel_git as git;
pub use orcharness_kernel_mcp as mcp;
pub use orcharness_kernel_python as kernel;
pub use orcharness_kernel_sandbox as sandbox;
pub use orcharness_kernel_search as search;
pub use orcharness_kernel_store::{journal, redact, transcript};

pub use orcharness_kernel_bench::{engines as probe, usecase};

pub use orcharness_kernel_core::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
    VERSION,
};
