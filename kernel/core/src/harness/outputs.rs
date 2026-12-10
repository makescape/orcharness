//! Host-side retention of long, inspected cell output.
#[cfg(unix)]
mod store;

use crate::secret_values::SecretValues;
use orcharness_kernel_frames::Stream;
use orcharness_kernel_python::Outcome;
use serde_json::{json, Value};
#[cfg(not(unix))]
use std::path::Path;

#[cfg(unix)]
pub(super) use store::OutputStore;

#[cfg(not(unix))]
pub(super) struct OutputStore;

#[cfg(not(unix))]
impl OutputStore {
    pub(super) fn open(_data: &Path, _task: &str, _worktree: &Path) -> Option<Self> {
        None
    }

    pub(super) fn accessible_path(&self) -> Option<&Path> {
        None
    }

    fn publish(&self, _text: &str, _modifiable: bool) -> Value {
        status("unsupported", 0, 0)
    }
}

const KEEP_FROM: usize = 16 * 1024;
const TRUNCATION_MARKER: &str = "\n[output truncated at 1 MiB]\n";
// Python may send its truncation marker after the last byte of OUTPUT_LIMIT.
const CELL_LIMIT: usize = 1024 * 1024 + TRUNCATION_MARKER.len();

/// Nothing is written while a cell runs. Inspect each stream and their frame order
/// separately, since a secret can span adjacent frames in any of those views.
#[derive(Default)]
pub(super) struct Capture {
    combined: String,
    streams: [String; 2],
    overflow: bool,
}

impl Capture {
    pub(super) fn push(&mut self, stream: Stream, text: &str) {
        self.overflow |= text.len() > CELL_LIMIT - self.combined.len();
        if !self.overflow {
            self.combined.push_str(text);
            self.streams[usize::from(stream == Stream::Stderr)].push_str(text);
        }
    }

    pub(super) fn finish(
        self,
        store: Option<&OutputStore>,
        outcome: Outcome,
        withheld: bool,
        values: &[&SecretValues],
        modifiable: bool,
    ) -> Option<Value> {
        let bytes = self.combined.len();
        if !matches!(outcome, Outcome::Ok | Outcome::Error) {
            return None;
        }
        if self.overflow {
            return Some(status("failed", bytes, 0));
        }
        if bytes <= KEEP_FROM {
            return None;
        }
        let holds_secret = |text: &str| {
            values.iter().any(|known| {
                !known.find(text).is_empty()
                    || text.strip_suffix(TRUNCATION_MARKER).is_some_and(|capped| {
                        crate::secret_values::stream::ready_end(known, capped) < capped.len()
                    })
            }) || !orcharness_kernel_store::redact::ranges(text).is_empty()
        };
        if withheld || holds_secret(&self.combined) || self.streams.iter().any(|s| holds_secret(s))
        {
            return Some(status("withheld", bytes, 0));
        }
        Some(match store {
            Some(store) => store.publish(&self.combined, modifiable),
            None => status(if cfg!(unix) { "failed" } else { "unsupported" }, bytes, 0),
        })
    }
}

fn status(status: &str, bytes: usize, removed: usize) -> Value {
    json!({ "status": status, "bytes": bytes, "removed": removed })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn long_capture() -> Capture {
        let mut capture = Capture::default();
        capture.push(Stream::Stdout, &"line\n".repeat(KEEP_FROM / 5 + 1));
        capture
    }

    #[test]
    fn retained_output_checks_each_stream_and_frame_order_in_full() {
        let values = SecretValues::new(&[(".env".into(), vec!["Zx9-value-0123".into()])]);
        let mut capture = long_capture();
        capture.push(Stream::Stdout, "Zx9-val");
        capture.push(Stream::Stderr, "ue-0123\n");
        let result = capture
            .finish(None, Outcome::Ok, false, &[&values], false)
            .unwrap();
        assert_eq!(result["status"], "withheld");
        assert!(result.get("path").is_none());

        let mut capture = long_capture();
        capture.push(Stream::Stderr, "-----BE");
        capture.push(Stream::Stdout, "other stream\n");
        capture.push(Stream::Stderr, "GIN PRIVATE KEY-----\n");
        capture.push(Stream::Stderr, &"a".repeat(3000));
        capture.push(Stream::Stderr, "\n-----END PRIVATE KEY-----");
        let result = capture
            .finish(None, Outcome::Error, false, &[&values], false)
            .unwrap();
        assert_eq!(result["status"], "withheld");
        assert!(result.get("path").is_none());
    }

    #[test]
    fn retained_output_withholds_the_start_of_a_secret_cut_by_the_kernel_cap() {
        let values = SecretValues::new(&[(".env".into(), vec!["Zx9-value-0123".into()])]);
        let mut capture = Capture::default();
        capture.push(Stream::Stdout, &"a".repeat(1024 * 1024 - 7));
        capture.push(Stream::Stdout, "Zx9-val");
        capture.push(Stream::Stdout, TRUNCATION_MARKER);
        let result = capture
            .finish(None, Outcome::Ok, false, &[&values], false)
            .unwrap();
        assert_eq!(result["status"], "withheld");
    }

    #[test]
    fn retained_output_does_not_publish_an_interrupted_or_overflowed_capture() {
        let values = SecretValues::default();
        let capture = long_capture();
        assert!(capture
            .finish(None, Outcome::Interrupted, false, &[&values], false)
            .is_none());

        let mut capture = long_capture();
        capture.push(Stream::Stdout, &"a".repeat(CELL_LIMIT));
        let result = capture
            .finish(None, Outcome::Ok, false, &[&values], false)
            .unwrap();
        assert_eq!(result["status"], "failed");
        assert!(result.get("path").is_none());
    }
}
