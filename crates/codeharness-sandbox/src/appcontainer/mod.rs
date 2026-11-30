//! Windows backend: every child runs in an AppContainer, which reads nothing of
//! the user's unless a DACL says so, and reaches no network without a capability.
//!
//! - A profile gets its own package SID, derived from what it may write, so a
//!   kernel can neither open another task's process nor the engine's.
//! - Each path of a profile gets an ACE for a capability named after the path.
//!   The grant is idempotent and stays valid for the next task of the same
//!   repository; only processes holding that capability benefit from it.
//! - `std::process::Command` cannot pass `SECURITY_CAPABILITIES`, so the child
//!   goes through a launcher, like `sandbox-exec` on macOS: [`launch`] creates it
//!   in a job that dies with the launcher, and exits when its parent dies.

mod acl;
mod job;
mod launch;
mod probe;
mod profile;
mod usage;

pub(crate) use launch::{
    available, command, launcher_path, set_home, unconfined_command, use_self_as_launcher,
};
pub use launch::{launch, LAUNCH_FLAG};
/// Experimental `sandbox.windows_trial_launch`, off, never run (`probe.rs`).
pub use probe::{windows_diagnosis, WindowsDiagnosis};
pub(crate) use profile::release;
pub use usage::{limit_job, JobUsage};
