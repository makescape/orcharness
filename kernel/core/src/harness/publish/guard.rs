//! What must never leave the machine by a publication: a push is read by
//! whoever reads `origin`. Before any branch is created:
//!
//! - a secret file the change adds or modifies ([`crate::taint::secret_location`]:
//!   the files taint and masking know, secret stores included) or a path under a
//!   protected path that is itself secret ([`crate::permissions::Policy::protected_prefix`]);
//! - a known secret value ([`crate::secret_values`]) in any form the masking
//!   detects, in the bytes of a blob the change adds or modifies.
//!
//! Neither has an override. One case publishes nothing new and passes
//! ([`held_at_base`]): a file the task modified that already held, at a base
//! `origin` has, every known value found in it, each in the same form. The remote
//! reads those bytes already; a value that is new there, or new in that form, or
//! a base `origin` does not have, stays refused. The values are those of the secret files of the
//! task's folder and of the project's folder (walked and read as the harness
//! does before a turn, [`super::super::secrets`]) and, for an open task, the ones
//! its harness masks (an instance's API key included). Blobs are read up to
//! bounds; what was not read whole is said in the result, never passed silently.
use super::super::secrets::{read, walk};
use crate::permissions::Policy;
use crate::secret_values::{Hit, SecretValues};
use crate::taint::secret_location;
use orcharness_kernel_git::publish::{read_blobs, BlobsRead, ChangedEntry};
use serde::Serialize;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes of one blob that are scanned; beyond, the blob is said in part.
pub(super) const BLOB_BYTES: u64 = 32 * 1024 * 1024;
/// Bytes scanned for one publication, all blobs together.
pub(super) const TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Time given to the scan.
pub(super) const SCAN_TIME: Duration = Duration::from_secs(30);
/// Paths a refusal names; the journal keeps up to [`JOURNALED`].
pub(super) const NAMED: usize = 10;
pub(super) const JOURNALED: usize = 50;
const CHUNK: usize = 1024 * 1024;

/// The secret paths the change publishes: secret by name or place, or under a
/// protected path that is itself secret (`.env`, a configured `.aws`).
pub(super) fn secret_paths(entries: &[ChangedEntry], policy: &Policy) -> Vec<String> {
    entries
        .iter()
        .filter(|entry| {
            secret_location(&entry.path).is_some()
                || policy
                    .protected_prefix(&entry.path)
                    .is_some_and(|prefix| secret_location(prefix).is_some())
        })
        .map(|entry| entry.path.clone())
        .collect()
}

/// The values known for the task: its folder's secret files, the project's, and
/// those its open harness masks. `cut` when a walk stopped at its bounds.
pub(super) struct Known {
    pub matchers: Vec<Arc<SecretValues>>,
    pub files: usize,
    pub cut: bool,
}

pub(super) fn known_values(folders: &[&Path], open: Option<Arc<SecretValues>>) -> Known {
    let mut known = Known {
        matchers: Vec::new(),
        files: 0,
        cut: false,
    };
    for folder in folders {
        let walked = walk(folder);
        known.cut |= walked.cut;
        let found: Vec<(String, Vec<String>)> = walked
            .files
            .iter()
            .filter_map(|path| read(folder, path))
            .map(|(path, _, values)| (path, values))
            .filter(|(_, values)| !values.is_empty())
            .collect();
        known.files += found.len();
        let values = SecretValues::new(&found);
        if !values.is_empty() {
            known.matchers.push(Arc::new(values));
        }
    }
    if let Some(open) = open.filter(|v| !v.is_empty()) {
        known.matchers.push(open);
    }
    known
}

/// A published path holding a known value: the file the value comes from and
/// its form, never the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(super) struct Found {
    pub path: String,
    pub file: String,
    pub form: &'static str,
}

/// What the scan of the published blobs covered.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretScan {
    /// Secret files whose values were looked for (the open task's own values aside).
    pub secret_files: usize,
    /// A walk for secret files stopped at its bounds: a deeper file is not known.
    pub walk_cut: bool,
    /// Number of changed files examined by the publication scan.
    pub scanned_files: usize,
    /// Total bytes examined by the publication scan.
    pub scanned_bytes: u64,
    /// Published paths not read to their end (size, total or time bound), at most
    /// [`JOURNALED`]: the human reads them before the platform's review.
    pub unscanned: Vec<String>,
    /// Count of all unscanned paths, including those omitted from the bounded list.
    pub unscanned_count: usize,
    /// Published paths that hold a known value the same file already held, in the
    /// same form, at a base `origin` has ([`held_at_base`]), at most [`JOURNALED`]:
    /// published, since nothing new is readable there. Absent when there is none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub already_published: Vec<String>,
    /// Count of all files containing only previously published known secret values.
    #[serde(skip_serializing_if = "is_zero")]
    pub already_published_count: usize,
}

fn is_zero(count: &usize) -> bool {
    *count == 0
}

/// A known value in one form, as the scans of one publication name it: the matcher
/// among [`Known::matchers`], and its pattern there. Never the value.
type Pattern = (usize, usize);

/// What blobs hold of the known values, read within bounds.
struct BlobsScan {
    /// Per blob, the patterns found in what was read of it.
    patterns: Vec<BTreeSet<Pattern>>,
    /// Per blob, whether it was read to its end.
    whole: Vec<bool>,
    bytes: u64,
}

/// A published path holding a known value.
#[derive(Debug)]
struct Holding {
    path: String,
    /// The blob the path held at the base, when it held one.
    base: Option<String>,
    patterns: BTreeSet<Pattern>,
    /// The published blob was read to its end: `patterns` is all it holds.
    whole: bool,
}

/// What [`scan`] found and covered.
#[derive(Debug)]
pub(super) struct Scanned {
    pub found: Vec<Found>,
    pub report: SecretScan,
    holding: Vec<Holding>,
}

/// Reads the blobs `ids` in chunks and looks for the known values in each, a value
/// cut between two chunks included.
fn scan_blobs(
    repo: &Path,
    ids: &[String],
    known: &Known,
    limits: (u64, u64, Duration),
) -> Result<BlobsScan, orcharness_kernel_git::GitError> {
    let (blob_bytes, total_bytes, time) = limits;
    let overlap = known
        .matchers
        .iter()
        .map(|m| m.longest())
        .max()
        .unwrap_or(1)
        .saturating_sub(1);
    let mut patterns: Vec<BTreeSet<Pattern>> = vec![BTreeSet::new(); ids.len()];
    let mut partial = vec![false; ids.len()];
    let mut ended = vec![false; ids.len()];
    let mut current = usize::MAX;
    let mut carry: Vec<u8> = Vec::new();
    let mut read_of_blob = 0u64;
    let mut total = 0u64;
    let mut visit = |index: usize, chunk: &[u8]| -> bool {
        if index != current {
            (current, read_of_blob) = (index, 0);
            carry.clear();
        }
        if chunk.is_empty() {
            ended[index] = true;
            return false;
        }
        let room = (blob_bytes - read_of_blob).min(total_bytes - total);
        let take = (chunk.len() as u64).min(room) as usize;
        let mut window = std::mem::take(&mut carry);
        window.extend_from_slice(&chunk[..take]);
        for (matcher, values) in known.matchers.iter().enumerate() {
            for pattern in values.find_patterns(&window) {
                patterns[index].insert((matcher, pattern));
            }
        }
        carry = window[window.len().saturating_sub(overlap)..].to_vec();
        read_of_blob += take as u64;
        total += take as u64;
        if take < chunk.len() {
            // A bound was reached inside this blob: the rest is not read.
            partial[index] = true;
            return false;
        }
        true
    };
    let deadline = Instant::now() + time;
    let outcome = read_blobs(repo, ids, CHUNK, deadline, &mut visit)?;
    let stopped = match outcome {
        BlobsRead::All => ids.len(),
        BlobsRead::Stopped(index) => index,
    };
    let whole = (0..ids.len())
        .map(|index| index < stopped && ended[index] && !partial[index])
        .collect();
    Ok(BlobsScan {
        patterns,
        whole,
        bytes: total,
    })
}

/// Reads every published blob (submodules aside) and looks for the known values
/// in it, a value cut between two chunks included.
pub(super) fn scan(
    repo: &Path,
    entries: &[ChangedEntry],
    known: &Known,
    limits: (u64, u64, Duration),
) -> Result<Scanned, orcharness_kernel_git::GitError> {
    let mut report = SecretScan {
        secret_files: known.files,
        walk_cut: known.cut,
        ..SecretScan::default()
    };
    let blobs: Vec<&ChangedEntry> = entries.iter().filter(|e| e.is_blob()).collect();
    if known.matchers.is_empty() || blobs.is_empty() {
        return Ok(Scanned {
            found: Vec::new(),
            report,
            holding: Vec::new(),
        });
    }
    let ids: Vec<String> = blobs.iter().map(|e| e.object.clone()).collect();
    let read = scan_blobs(repo, &ids, known, limits)?;
    let mut found: Vec<Found> = Vec::new();
    let mut holding = Vec::new();
    let mut unscanned = Vec::new();
    for (index, entry) in blobs.iter().enumerate() {
        match read.whole[index] {
            true => report.scanned_files += 1,
            false => unscanned.push(entry.path.clone()),
        }
        let patterns = &read.patterns[index];
        if patterns.is_empty() {
            continue;
        }
        for (matcher, pattern) in patterns {
            let Some(Hit { file, form }) = known.matchers[*matcher].pattern_hit(*pattern) else {
                continue;
            };
            let hit = Found {
                path: entry.path.clone(),
                file,
                form: form.describe(),
            };
            if !found.contains(&hit) {
                found.push(hit);
            }
        }
        holding.push(Holding {
            path: entry.path.clone(),
            base: entry.base.clone(),
            patterns: patterns.clone(),
            whole: read.whole[index],
        });
    }
    report.scanned_bytes = read.bytes;
    report.unscanned_count = unscanned.len();
    unscanned.truncate(JOURNALED);
    report.unscanned = unscanned;
    Ok(Scanned {
        found,
        report,
        holding,
    })
}

/// Of the paths where [`scan`] found a known value, those whose file at the base
/// already held every one of them, in the same form: the published blob and the
/// base's were both read to their end, and nothing found in the first is missing
/// from the second. Such a path publishes no value its base does not show already;
/// whether the base itself is on `origin` is the caller's to check
/// ([`orcharness_kernel_git::publish::on_origin`]). An added file, a blob read in part or a
/// value in a new form is never among them.
pub(super) fn held_at_base(
    repo: &Path,
    scanned: &Scanned,
    known: &Known,
    limits: (u64, u64, Duration),
) -> Result<Vec<String>, orcharness_kernel_git::GitError> {
    let modified: Vec<(&Holding, String)> = scanned
        .holding
        .iter()
        .filter(|held| held.whole)
        .filter_map(|held| Some((held, held.base.clone()?)))
        .collect();
    if modified.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = modified.iter().map(|(_, base)| base.clone()).collect();
    let read = scan_blobs(repo, &ids, known, limits)?;
    Ok(modified
        .iter()
        .enumerate()
        .filter(|(index, (held, _))| {
            read.whole[*index] && held.patterns.is_subset(&read.patterns[*index])
        })
        .map(|(_, (held, _))| held.path.clone())
        .collect())
}

/// `paths` for a sentence: the first [`NAMED`], then how many more.
pub(super) fn named(paths: &[String]) -> String {
    let mut text = paths
        .iter()
        .take(NAMED)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    if paths.len() > NAMED {
        text.push_str(&format!(" and {} others", paths.len() - NAMED));
    }
    text
}
