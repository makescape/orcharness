//! Transcripts: one JSONL file per task, `<data>/transcripts/<task>.jsonl`,
//! the journal projected as a conversation (the shape of Cursor's
//! `agent-transcripts`). The journal stays the source of truth: a transcript
//! holds nothing the journal does not, is already redacted, and can always be
//! rebuilt from it ([`rebuild`], `termorcharness journal transcript --rebuild`).
//!
//! Each line is an [`Entry`] that carries the `seq` of the journal event it
//! comes from, so a reader can tell how far the file is up to date.
//!
//! - [`model`]: the line format (domain types, versioned by [`FORMAT`])
//! - [`projection`]: journal events → entries, pure and deterministic
//! - [`store`]: files of the transcripts (path, atomic write, rebuild, verify)
//! - [`writer`]: follows the journal as it is written, heals at the next event
mod model;
mod projection;
mod store;
mod writer;

pub use model::{Block, Entry, Executor, ImageRef, MessageKind, Role};
pub use projection::{project, Projector};
pub use store::{path, rebuild, verify, write, Sync};
pub use writer::Transcripts;

use crate::journal::JournalError;

/// Version of the line format, written in every entry (`v`).
pub const FORMAT: u32 = 1;
/// Directory of the transcripts, inside the data directory.
pub const DIR: &str = "transcripts";
/// Longest text kept in one block; the journal keeps the full text.
pub const MAX_TEXT: usize = 32 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum TranscriptError {
    #[error("identifiant de tâche invalide pour un fichier : {0:?}")]
    InvalidTaskId(String),
    #[error("transcription : {0}")]
    Io(#[from] std::io::Error),
    #[error("transcription : JSON {0}")]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Journal(#[from] JournalError),
    #[error("verrou des transcriptions empoisonné")]
    Lock,
}
