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
//! Needs Landlock ABI 4 (Linux 6.7) and unprivileged user namespaces. Where only
//! `/usr/bin/bwrap` may make them (Ubuntu's AppArmor restriction, with a profile
//! for bwrap alone), the launcher runs inside bwrap and confines the same (`bwrap`).
//! Where the namespaces are refused to both (Ubuntu 23.10 and later with
//! `kernel.apparmor_restrict_unprivileged_userns=1`, a container's seccomp
//! profile), the backend falls back to Landlock and seccomp alone
//! (`landlock_only`, Landlock ABI 6, Linux 6.12): partial confinement, said with
//! its cause and what it loses in the status every client reads
//! (`partial_reason`). Kernels and engines still start; what it loses:
//!
//! - the denied roots are unreadable but not hidden (names and sizes visible to
//!   `stat`), and the machine's other processes stay visible in /proc;
//! - a protected path beneath a writable root holds only because its folder
//!   takes no new entry, nor loses or renames one (`rules::writable_around`): at
//!   the worktree's root, and the whole `.git` is read-only, so git cannot
//!   commit from the kernel;
//! - chmod, chown, utime and extended attributes (read or written) are refused
//!   everywhere;
//! - an engine with a server of its own (`EngineLoopback`) is refused;
//! - no PID namespace: a keeper kills every descendant when the program ends or
//!   the launcher dies; only a keeper killed itself leaves them.
//!
//! Without Landlock ABI 4, or without namespaces nor ABI 6, no backend:
//! orcharness refuses to start, and says what to enable. The bench
//! container's read-only kernel (feature `container`) uses the same mode.

mod absent;
mod bwrap;
mod diagnose;
mod egress;
mod filter;
mod landlock_only;
mod launcher;
pub mod mission_scope;
mod ns;
mod plan;
mod rules;
mod run;

#[cfg(feature = "container")]
pub(crate) use landlock_only::{command as landlock_only_command, status as landlock_only_status};
pub use launcher::LAUNCH_FLAG;
pub(crate) use launcher::{command, loopback_status, partial_reason, status, use_self_as_launcher};
pub use run::launch;
