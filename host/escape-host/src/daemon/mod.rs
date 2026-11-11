//! The harness as a daemon: the tasks live in a process of their own, and a window
//! reaches them over a socket, in the JSON lines of [`crate::rpc`]. Closing the window
//! leaves the agents at work, and opening one reads them back from the journal.
//!
//! Two daemons share this code. `escape-server` on a machine reached over SSH, built
//! with the `host` backend of `escape-sandbox` (no sandbox there, by the user's choice
//! of host), and `escaped` on this machine (DEV-ESC-46), built without it: its tasks
//! run in the sandbox of the machine, as in the window.
//!
//! - [`gate`]: a shutdown never races a start
//! - [`outbox`]: one queue and one writer per client, a slow one is dropped
//! - [`instance`]: one daemon per data directory, never beside a window's own harness
//! - [`client`]: the window's end of the lines
//! - [`local`]: `escaped`, its socket in the data directory, its start and its build
//!
//! Unix only for now: on Windows `escaped` says why it does not run, and the window
//! keeps the harness in its own process.

pub mod client;
pub mod gate;
pub mod instance;
pub mod local;
pub mod outbox;
#[cfg(unix)]
mod serve;

#[cfg(unix)]
pub use serve::{bind, outbox_of, Daemon};

// Calls that may start or change work on disk: none passes a reserved shutdown. Read from
// the method table (`escape_rpc::methods`), where a method of [`crate::rpc::dispatch`]
// says whether it starts work.
pub use escape_rpc::STARTS_WORK;
