//! Reads an ordered list of files and keeps their matching lines, in order,
//! until `max_results` lines or the reply budget. Shared by both engines: the
//! scan gives it every file, the index only its candidates.
use crate::matcher::Matcher;
use crate::read::Root;
use crate::reply::{FileHits, MAX_REPLY_BYTES};
use crate::request::GrepRequest;
use rayon::prelude::*;

/// Files read in parallel per step; the stop decision is taken between steps,
/// so the result does not depend on thread timing.
const STEP: usize = 256;

/// Matches, omissions and limit status after scanning the selected files.
#[derive(Debug, Default)]
pub struct Found {
    /// Returned matching files in input path order.
    pub hits: Vec<FileHits>,
    /// Number of matching lines retained.
    pub lines: usize,
    /// Whether the matching-line limit was reached.
    pub limit_hit: bool,
    /// Whether the serialized reply size budget caused omissions.
    pub truncated: bool,
    /// Number of candidates skipped for an unreadable or unsupported file.
    pub skipped: usize,
}

/// Scans the selected paths in bounded batches and collects ordered, capped results.
pub fn run(root: &Root, paths: &[String], matcher: &Matcher, request: &GrepRequest) -> Found {
    let mut found = Found::default();
    let mut bytes = 0;
    for step in paths.chunks(STEP) {
        let budget = request.max_results - found.lines;
        let results: Vec<Option<Result<(Vec<_>, usize), ()>>> = step
            .par_iter()
            .map(|path| match root.read(path) {
                Err(_) => Some(Err(())),
                Ok(text) => matcher
                    .lines(&text, request.before, request.after, budget)
                    .map(Ok),
            })
            .collect();
        for (path, result) in step.iter().zip(results) {
            let (lines, matched) = match result {
                None => continue,
                Some(Err(())) => {
                    found.skipped += 1;
                    continue;
                }
                Some(Ok(hit)) => hit,
            };
            let take = matched.min(request.max_results - found.lines);
            // Keep lines up to the `take`-th match (context after it included).
            let mut seen = 0;
            let mut kept = Vec::new();
            for line in lines {
                if line.matched {
                    if seen == take {
                        break;
                    }
                    seen += 1;
                }
                bytes += line.text.len();
                if bytes > MAX_REPLY_BYTES {
                    found.truncated = true;
                    break;
                }
                kept.push(line);
            }
            if !kept.is_empty() {
                found.lines += kept.iter().filter(|l| l.matched).count();
                found.hits.push(FileHits {
                    path: path.clone(),
                    lines: kept,
                });
            }
            if found.lines >= request.max_results {
                found.limit_hit = true;
            }
            if found.limit_hit || found.truncated {
                return found;
            }
        }
    }
    found
}
