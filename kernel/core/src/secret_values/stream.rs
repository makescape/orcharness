//! Masking a cell's output as it comes, chunk by chunk: a value cut between
//! two chunks is masked all the same. A chunk is let through up to the first
//! place where a form of a value may start without being complete yet; the
//! rest waits for the next chunk of its stream, or for the end of the cell.
//! Without a value of the task, nothing waits.
use super::{Hit, SecretValues};

/// Masks known values across separately buffered stdout and stderr chunks.
#[derive(Debug, Default)]
pub struct StreamMasker {
    /// What waits, for stdout (0) and stderr (1).
    pending: [String; 2],
}

impl StreamMasker {
    /// What of `chunk` (of `stream`, 0 or 1) may be published now, masked, and what was found.
    pub fn push(
        &mut self,
        values: &SecretValues,
        stream: usize,
        chunk: &str,
    ) -> (String, Vec<Hit>) {
        if values.is_empty() && self.pending[stream].is_empty() {
            return (chunk.to_owned(), Vec::new());
        }
        let mut buffer = std::mem::take(&mut self.pending[stream]);
        buffer.push_str(chunk);
        let ready = ready_end(values, &buffer);
        self.pending[stream] = buffer.split_off(ready);
        masked(values, buffer)
    }

    /// At the end of the cell: what still waited, per stream, masked.
    pub fn finish(&mut self, values: &SecretValues) -> Vec<(usize, String, Vec<Hit>)> {
        let mut out = Vec::new();
        for (stream, pending) in self.pending.iter_mut().enumerate() {
            if !pending.is_empty() {
                let (text, hits) = masked(values, std::mem::take(pending));
                out.push((stream, text, hits));
            }
        }
        out
    }
}

fn masked(values: &SecretValues, text: String) -> (String, Vec<Hit>) {
    match values.mask(&text) {
        Some((masked, hits)) => (masked, hits),
        None => (text, Vec::new()),
    }
}

/// Where what may be published ends: before the first form that may still be
/// growing at the end of `buffer`, and never inside a complete one.
pub(crate) fn ready_end(values: &SecretValues, buffer: &str) -> usize {
    if values.longest == 0 {
        return buffer.len();
    }
    let from = buffer.len().saturating_sub(values.longest - 1);
    let mut end = (from..buffer.len())
        .filter(|&at| buffer.is_char_boundary(at))
        .find(|&at| values.starts_a_form(&buffer[at..]))
        .unwrap_or(buffer.len());
    for found in values.automaton.iter().flat_map(|a| a.find_iter(buffer)) {
        if found.start() < end && found.end() > end {
            end = found.start();
            break;
        }
    }
    end
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::secret_values::merge;
    use orcharness_kernel_store::redact::REDACTED;

    const VALUE: &str = "Zx9-s3cr3t-Value-0123";

    fn values() -> SecretValues {
        SecretValues::new(&[(".env".into(), vec![VALUE.into()])])
    }

    fn run(values: &SecretValues, chunks: &[&str]) -> (String, Vec<Hit>) {
        let mut stream = StreamMasker::default();
        let mut out = String::new();
        let mut all = Vec::new();
        for chunk in chunks {
            let (text, hits) = stream.push(values, 0, chunk);
            out.push_str(&text);
            merge(&mut all, hits);
        }
        for (_, text, hits) in stream.finish(values) {
            out.push_str(&text);
            merge(&mut all, hits);
        }
        (out, all)
    }

    #[test]
    fn a_value_cut_between_two_chunks_is_masked_and_never_published_in_part() {
        let values = values();
        let mut stream = StreamMasker::default();
        let (first, hits) = stream.push(&values, 0, "key: Zx9-s3cr");
        assert_eq!(first, "key: ", "the start of the value waits");
        assert!(hits.is_empty());
        let (second, hits) = stream.push(&values, 0, "3t-Value-0123\nnext line\n");
        assert_eq!(second, format!("{REDACTED}\nnext line\n"));
        assert_eq!(hits.len(), 1);
        assert!(stream.finish(&values).is_empty());

        // Byte by byte, the same.
        let text = format!("a {VALUE} b");
        let bytes: Vec<String> = text.chars().map(String::from).collect();
        let chunks: Vec<&str> = bytes.iter().map(String::as_str).collect();
        assert_eq!(run(&values, &chunks).0, format!("a {REDACTED} b"));
    }

    /// A value after `Bearer `, cut between two chunks: the value waits whole and
    /// leaves masked; `Bearer ` is published before it, as with any value.
    #[test]
    fn a_value_after_a_known_prefix_cut_between_two_chunks_is_masked_whole() {
        let base64 = "Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6";
        let values = SecretValues::new(&[(".env".into(), vec![base64.into()])]);
        let text = format!("Authorization: Bearer {base64}\nnext\n");
        for cut in 23..text.len() - 6 {
            let mut stream = StreamMasker::default();
            let (first, _) = stream.push(&values, 0, &text[..cut]);
            assert_eq!(first, "Authorization: Bearer ", "cut at {cut}");
            let (second, hits) = stream.push(&values, 0, &text[cut..]);
            assert_eq!(second, format!("{REDACTED}\nnext\n"), "cut at {cut}");
            assert_eq!(hits.len(), 1);
        }
    }

    #[test]
    fn ordinary_output_is_not_held_back() {
        let values = values();
        let mut stream = StreamMasker::default();
        assert_eq!(stream.push(&values, 0, "hello\n").0, "hello\n");
        assert_eq!(stream.push(&values, 1, "warning\n").0, "warning\n");
        // A start that turns out to be something else is published at the end.
        let (out, hits) = run(&values, &["ends with Zx9-s3"]);
        assert_eq!(out, "ends with Zx9-s3");
        assert!(hits.is_empty());
        let empty = SecretValues::default();
        assert_eq!(StreamMasker::default().push(&empty, 0, "Zx9").0, "Zx9");
    }
}
