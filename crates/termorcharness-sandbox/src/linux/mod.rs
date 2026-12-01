//! Linux backend: every child goes through a launcher (see [`launch`]), like
//! `sandbox-exec` on macOS and the AppContainer launcher on Windows.
//!
//! - Files: Landlock. It only grants, so the system is granted root by root
//!   around the denied roots (the homes, `/tmp`, `/run/user`…), the task's
//!   paths on top. In a private mount namespace, the denied roots are hidden
//!   under an empty tmpfs with the task's paths bound back (Landlock lets
//!   `stat` through), and a protected path beneath a writable root is bound
//!   read-only over itself (Landlock cannot take a right back).
//! - Network: Landlock for TCP (none for the kernel, 443 and 53 for an engine,
//!   any port out for a networked server, never a listening port), seccomp for
//!   the socket families (no UDP, raw or Unix socket for the kernel). An engine
//!   with a server of its own (`EngineLoopback`) gets a network namespace whose
//!   loopback is its own, and reaches the outside through the launcher (`egress`).
//! - Processes: a PID namespace whose init dies with the launcher, so the
//!   kernel kills whatever a cell left behind, `setsid` included.
//!
//! Needs Landlock ABI 4 (Linux 6.7) and unprivileged user namespaces; without
//! either, no backend: termorcharness refuses to start, and says what to enable.
//!
//! The bench build alone (feature `container`) adds a mode without namespaces
//! for the read-only kernel of an auxiliary session in its container
//! (`landlock_only`): the default build neither compiles nor parses it.

mod absent;
mod diagnose;
mod egress;
mod filter;
#[cfg(feature = "container")]
mod landlock_only;
mod launcher;
mod ns;
mod plan;
mod rules;
mod run;

#[cfg(feature = "container")]
pub(crate) use landlock_only::{command as landlock_only_command, status as landlock_only_status};
pub use launcher::LAUNCH_FLAG;
pub(crate) use launcher::{command, loopback_status, status, use_self_as_launcher};
pub use run::launch;
