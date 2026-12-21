//! The harness as a daemon: the tasks live in a process of their own, and a window
//! reaches them over a socket, in the JSON lines of [`crate::rpc`]. Closing the window
//! leaves the agents at work, and opening one reads them back from the journal.
//!
//! Two daemons share this code. `orcharness-kernel-server` on a machine reached over SSH, built
//! with the `host` backend of `orcharness-kernel-sandbox` (no sandbox there, by the user's choice
//! of host), and `orcharness-kerneld` on this machine (DEV-ESC-46), built without it: its tasks
//! run in the sandbox of the machine, as in the window.
//!
//! - [`gate`]: a shutdown never races a start
//! - [`outbox`]: one queue and one writer per client, a slow one is dropped
//! - [`instance`]: one daemon per data directory, never beside a window's own harness
//! - [`client`]: the window's end of the lines
//! - [`local`]: `orcharness-kerneld`, its socket in the data directory, its start and its build
//!
//! The socket is Unix only: on Windows `orcharness-kerneld` serves the single client of its
//! standard streams (`--stdio`, [`Daemon::serve_stdio`]), or the window keeps the
//! harness in its own process.

pub mod client;
pub mod gate;
pub mod instance;
pub mod local;
pub mod outbox;
mod serve;

pub use serve::Daemon;
#[cfg(unix)]
pub use serve::{bind, outbox_of};

/// Socket buffers of a connection, both ends: with the default 8 KiB, a reply of
/// some MiB crosses in hundreds of write and wake-up rounds. Only speed depends on
/// it: a system that refuses keeps its default, and the connection works the same.
#[cfg(unix)]
pub fn widen_buffers(stream: &std::os::unix::net::UnixStream) {
    use std::os::fd::AsRawFd;
    let size: libc::c_int = 1024 * 1024;
    for option in [libc::SO_SNDBUF, libc::SO_RCVBUF] {
        // SAFETY: a valid descriptor, and a pointer to an int of the size given.
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                std::ptr::addr_of!(size).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

// Calls that may start or change work on disk: none passes a reserved shutdown. Read from
// the method table (`orcharness_rpc::methods`), where a method of [`crate::rpc::dispatch`]
// says whether it starts work.
pub use orcharness_rpc::STARTS_WORK;
