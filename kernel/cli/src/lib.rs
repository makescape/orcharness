//! termorch v2, harness: the CLI on top of the crates of the reference schema
//! in `docs/`. This library only re-exports them, under
//! their former module names; the bench lives in `termorch-kernel-bench`.

pub use termorch_kernel_core::{
    analysis, engine, flags, harness, image, permissions, refusal, secret_values, taint, usage,
};
pub use termorch_kernel_engine_acp as acp;
pub use termorch_kernel_engine_claude as claude;
pub use termorch_kernel_engine_codex as codex;
pub use termorch_kernel_frames as protocol;
pub use termorch_kernel_git as git;
pub use termorch_kernel_mcp as mcp;
pub use termorch_kernel_python as kernel;
pub use termorch_kernel_sandbox as sandbox;
pub use termorch_kernel_search as search;
pub use termorch_kernel_store::{journal, redact, transcript};

pub use termorch_kernel_bench::{engines as probe, usecase};

pub use termorch_kernel_core::{
    EventSink, Harness, HarnessConfig, HarnessError, HarnessStatus, NullSink, Task, TurnSummary,
    VERSION,
};
