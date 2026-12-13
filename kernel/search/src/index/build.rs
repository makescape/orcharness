//! Builds the index of a commit from its blobs, not from the worktree: the
//! content is exactly the commit's, even while the agent writes files.
use super::format::{self, FormatError, List, Meta};
use super::trigram::{self, Trigram};
use crate::read::{is_binary, MAX_FILE_BYTES};
use orcharness_kernel_git::GitError;
use rayon::prelude::*;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// Blobs handed to the trigram threads at once.
const BATCH: usize = 1024;

/// Failure to construct the search index for one Git commit.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    /// Reading the commit tree or its blobs failed.
    #[error("git: {0}")]
    Git(#[from] GitError),
    /// Index generation or validation failed.
    #[error(transparent)]
    Format(#[from] FormatError),
    /// Indexing exceeded the declared total text-byte budget.
    #[error("more than {0} bytes of text: no index")]
    TooLarge(u64),
    /// The task closed before index generation completed.
    #[error("build cancelled (task closed)")]
    Cancelled,
}

struct Lists {
    lists: HashMap<Trigram, List>,
    indexed: usize,
    text_bytes: u64,
}

impl Lists {
    fn add(&mut self, batch: &mut Vec<(u32, Vec<u8>)>) {
        let per_file: Vec<(u32, Option<Vec<Trigram>>)> = batch
            .par_drain(..)
            .map_init(trigram::scratch, |seen, (id, content)| {
                let text = content.len() as u64 <= MAX_FILE_BYTES && !is_binary(&content);
                (id, text.then(|| trigram::of_file(&content, seen)))
            })
            .collect();
        // Ids arrive in order, as delta encoding requires.
        for (id, trigrams) in per_file {
            let Some(trigrams) = trigrams else { continue };
            self.indexed += 1;
            for t in trigrams {
                self.lists.entry(t).or_default().push(id);
            }
        }
    }
}

/// Writes the index of `commit` into the empty directory `out`.
pub fn build(
    worktree: &Path,
    commit: &str,
    out: &Path,
    max_text_bytes: u64,
    cancel: &AtomicBool,
) -> Result<Meta, BuildError> {
    let (files, _) = orcharness_kernel_git::files::tree(worktree, commit)?;
    let oids: Vec<String> = files.iter().map(|f| f.oid.clone()).collect();
    let mut lists = Lists {
        lists: HashMap::new(),
        indexed: 0,
        text_bytes: 0,
    };
    let mut batch = Vec::with_capacity(BATCH);
    let mut too_large = false;
    orcharness_kernel_git::files::read_blobs(worktree, &oids, |id, content| {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        lists.text_bytes += content.len() as u64;
        if lists.text_bytes > max_text_bytes {
            too_large = true;
            return false;
        }
        batch.push((id as u32, content));
        if batch.len() == BATCH {
            lists.add(&mut batch);
        }
        true
    })?;
    if too_large {
        return Err(BuildError::TooLarge(max_text_bytes));
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(BuildError::Cancelled);
    }
    lists.add(&mut batch);
    let meta = Meta {
        version: format::VERSION,
        commit: commit.to_owned(),
        files: files.len(),
        indexed: lists.indexed,
        text_bytes: lists.text_bytes,
    };
    let paths: Vec<String> = files.into_iter().map(|f| f.path).collect();
    format::write(out, &meta, &paths, lists.lists.into_iter().collect())?;
    Ok(meta)
}
