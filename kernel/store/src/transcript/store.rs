//! Files of the transcripts: `<dir>/<task>.jsonl`, 0600 in a 0700 directory,
//! replaced atomically, compared with the journal by [`verify`].
use super::model::Entry;
use super::projection::project;
use super::TranscriptError;
use crate::journal::{Event, Journal};
use serde::Serialize;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

/// File name of a transcript. Task ids come from the journal, so they are
/// checked here as well: no separator, no leading dot, nothing to traverse.
pub fn path(dir: &Path, task_id: &str) -> Result<PathBuf, TranscriptError> {
    let ok = !task_id.is_empty()
        && task_id.len() <= 128
        && !task_id.starts_with('.')
        && task_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'));
    if !ok {
        return Err(TranscriptError::InvalidTaskId(task_id.into()));
    }
    Ok(dir.join(format!("{task_id}.jsonl")))
}

pub(super) fn line(entry: &Entry) -> Result<Vec<u8>, TranscriptError> {
    let mut bytes = serde_json::to_vec(entry)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    orcharness_kernel_platform::private_dir(dir)
}

/// Replaces the transcript of a task, atomically (temporary file + rename).
pub fn write(dir: &Path, task_id: &str, entries: &[Entry]) -> Result<PathBuf, TranscriptError> {
    let target = path(dir, task_id)?;
    ensure_dir(dir)?;
    let temporary = dir.join(format!(".{task_id}.jsonl.tmp"));
    let mut file = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true),
    )
    .open(&temporary)?;
    let mut bytes = Vec::new();
    for entry in entries {
        bytes.extend(line(entry)?);
    }
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&temporary, &target)?;
    Ok(target)
}

/// Reprojects a task from the journal and rewrites its file.
pub fn rebuild(dir: &Path, journal: &Journal, task_id: &str) -> Result<PathBuf, TranscriptError> {
    write(dir, task_id, &project(&journal.task_events(task_id)?))
}

/// Comparison of the saved transcript and the journal projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Sync {
    /// Every saved entry matches the projection in order.
    InSync,
    /// The task has no saved transcript file.
    Missing,
    /// First line (1-based) that differs; past the end when lines are missing.
    #[serde(rename_all = "camelCase")]
    Diverged {
        /// One-based index of the first differing entry or missing line.
        line: usize,
        /// Number of entries projected from the journal.
        expected: usize,
        /// Number of lines present in the saved file.
        found: usize,
    },
}

/// Compares the file of a task with the projection of its journal events.
pub fn verify(dir: &Path, task_id: &str, events: &[Event]) -> Result<Sync, TranscriptError> {
    let target = path(dir, task_id)?;
    let file = match File::open(&target) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Sync::Missing),
        Err(e) => return Err(e.into()),
    };
    let expected = project(events);
    let mut found = 0;
    let mut first_difference = None;
    for (index, text) in BufReader::new(file).lines().enumerate() {
        let text = text?;
        found += 1;
        let same = serde_json::from_str::<Entry>(&text)
            .ok()
            .is_some_and(|entry| expected.get(index) == Some(&entry));
        if !same && first_difference.is_none() {
            first_difference = Some(index + 1);
        }
    }
    if first_difference.is_none() && found != expected.len() {
        first_difference = Some(found.min(expected.len()) + 1);
    }
    Ok(match first_difference {
        None => Sync::InSync,
        Some(line) => Sync::Diverged {
            line,
            expected: expected.len(),
            found,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_cannot_orcharness_kernel_the_directory() {
        let dir = Path::new("/x");
        for bad in ["", "../a", "a/b", ".hidden", "a\0b", &"a".repeat(129)] {
            assert!(path(dir, bad).is_err(), "{bad:?}");
        }
        assert_eq!(
            path(dir, "fix-42_b.1").unwrap(),
            dir.join("fix-42_b.1.jsonl")
        );
    }
}
