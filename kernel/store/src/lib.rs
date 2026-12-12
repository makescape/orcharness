//! Local storage of the harness (block 9 of the schema): the SQLite WAL
//! journal, written before anything is published, and the redaction applied
//! to everything that is stored or leaves the machine, and the transcripts
//! projected from the journal, one JSONL file per task.
#![deny(missing_docs)]

pub mod journal;
pub mod redact;
pub mod transcript;
pub mod turn_edits;
