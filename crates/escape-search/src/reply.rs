//! What a search returns to the kernel, and the summary kept in the journal
//! (the lines themselves reach the model through the cell, not the journal).
use serde::Serialize;
use serde_json::{json, Value};

/// Longest line text returned; longer lines end with `…`.
pub const MAX_LINE_CHARS: usize = 300;
/// Bound on the text of all returned lines.
pub const MAX_REPLY_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    /// 1-based.
    pub number: u64,
    pub text: String,
    /// `false` for a context line.
    pub matched: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileHits {
    pub path: String,
    pub lines: Vec<Line>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    /// Every file of the worktree read (phase 1, or no usable index).
    Scan,
    /// Candidates from the index of the base commit, plus changed files.
    Index,
}

/// State of the index when the search ran (phase 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IndexState {
    Off,
    Building,
    Ready {
        commit: String,
        /// Files read directly because they may differ from the commit.
        changed: usize,
        /// How the changed files were found: `watch` or `git`.
        changes_from: &'static str,
    },
    TooLarge {
        bytes: u64,
    },
    Failed {
        error: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub engine: Engine,
    /// Files the matcher had to read.
    pub candidates: usize,
    pub elapsed_ms: u64,
    pub index: IndexState,
    /// Files left out: binary, too large, unreadable, not UTF-8 names.
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrepReply {
    pub matches: Vec<FileHits>,
    pub files: usize,
    /// Matching lines returned.
    pub lines: usize,
    /// `max_results` reached: there may be more matches.
    pub limit_hit: bool,
    /// The reply reached [`MAX_REPLY_BYTES`]: lines were left out.
    pub truncated: bool,
    pub stats: Stats,
}

impl GrepReply {
    /// For the journal: counts and how the search ran, no file content.
    pub fn summary(&self) -> Value {
        json!({
            "files": self.files, "lines": self.lines, "limitHit": self.limit_hit,
            "truncated": self.truncated, "stats": self.stats,
        })
    }
}

pub fn cap_line(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim_end_matches('\r');
    match text.char_indices().nth(MAX_LINE_CHARS) {
        Some((cut, _)) => format!("{}…", &text[..cut]),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_lines_are_cut_on_a_char_boundary() {
        assert_eq!(cap_line(b"court\r"), "court");
        let long = "é".repeat(400);
        let cut = cap_line(long.as_bytes());
        assert_eq!(cut.chars().count(), MAX_LINE_CHARS + 1);
        assert!(cut.ends_with('…'));
    }
}
