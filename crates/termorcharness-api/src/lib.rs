//! Local read-only API over the journal, in the spirit of Cursor's agent
//! store service but local: list tasks, read their events and transcripts,
//! run the health check, search, and follow new events.
//!
//! Validated deviation from the schema ("no listening socket"): HTTP/1.1
//! on a Unix socket only, `<data>/api.sock`, mode 0600 in the 0700 data
//! directory, and peers with another uid are dropped. No TCP, no CORS, no
//! write route: the journal is opened `query_only`, so SQLite itself refuses
//! writes. What it serves is already redacted.
//!
//! | Route | Response |
//! | --- | --- |
//! | `GET /v1/health` | version, `lastSeq` |
//! | `GET /v1/tasks?since=24h` | per-task summary (`journal check`) |
//! | `GET /v1/tasks/{id}/events?after=0&limit=200` | task events |
//! | `GET /v1/tasks/{id}/transcript` | NDJSON transcript, projected from the journal |
//! | `GET /v1/check?since=24h&task=id` | rapport complet, transcriptions comprises |
//! | `GET /v1/outcomes?since=24h` | what worked and failed: turns, cells, sub-agents, latest errors |
//! | `GET /v1/search?q=…&limit=50` | recherche FTS5 |
//! | `GET /v1/events?after=N&wait=30` | stream: wait at most `wait` s for an event after `N` |
//!
//! - [`server`]: socket, peers, connection limits (infrastructure)
//! - [`routes`]: what each route reads from the journal (application)
//! - [`query`] and [`reply`]: query strings in, JSON and NDJSON out
//! - [`client`]: one GET over the socket, for the CLI and the tests
mod client;
mod query;
mod reply;
mod routes;
mod server;

pub use client::{get, get_blocking, ApiResponse};
mod transport;
pub use server::{bind, serve_blocking, serve_in_background, socket_path, Server};

use std::path::PathBuf;
use std::time::Duration;
use termorcharness_store::journal::JournalError;

pub const VERSION: &str = "v1";
/// Socket file, inside the data directory.
pub const SOCKET_FILE: &str = "api.sock";
pub const DEFAULT_LIMIT: u32 = 200;
pub const MAX_LIMIT: u32 = 1000;
pub const MAX_WAIT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("socket de l'API : {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "chemin du socket trop long ({0} octets, 103 au plus) : choisis un --socket plus court"
    )]
    PathTooLong(usize),
    #[error("une API écoute déjà sur {0}")]
    AlreadyRunning(PathBuf),
    #[error("{0} existe et n'est pas un socket : rien n'est supprimé")]
    NotASocket(PathBuf),
    #[error("requête HTTP : {0}")]
    Http(#[from] hyper::Error),
    #[error("réponse de l'API : {0}")]
    Response(String),
}
