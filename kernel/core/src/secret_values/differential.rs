//! The rule of the union (29/11/2026): on no input does the new masking show a
//! byte of a secret that the old one hid. The old code is kept here as it was:
//! the redaction of `orcharness-kernel-store` before `redact::ranges` (prefix after
//! prefix, each over the output of the previous one), the exact masking, and the
//! orders the callers applied them in. Each text is followed byte by byte through
//! both, and every original byte the old chain replaced must be replaced by the new.
use super::{sanitize_all, sanitize_ranges, stream, SecretValues, StreamMasker};
use orcharness_kernel_store::redact::{self, REDACTED};
use std::ops::Range;

// ---- The old redaction, verbatim (orcharness-kernel-store/src/redact.rs before the union).

const PREFIXES: &[(&str, usize)] = &[
    ("sk-ant-", 16),
    ("sk-proj-", 16),
    ("sk-", 32),
    ("ghp_", 30),
    ("gho_", 30),
    ("github_pat_", 30),
    ("xoxb-", 20),
    ("AKIA", 16),
    ("Bearer ", 20),
];

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.'
}

fn old_redact(text: &str) -> String {
    let mut out = redact_pem(text);
    for (prefix, min) in PREFIXES {
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(prefix) {
            let body_start = at + prefix.len();
            let body_len = rest[body_start..]
                .char_indices()
                .find(|(_, c)| !is_token_char(*c))
                .map_or(rest.len() - body_start, |(i, _)| i);
            // A token glued to a preceding word ("task-sk-…") is still a token.
            if body_len >= *min {
                result.push_str(&rest[..at]);
                result.push_str(REDACTED);
            } else {
                result.push_str(&rest[..body_start + body_len]);
            }
            rest = &rest[body_start + body_len..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

fn redact_pem(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        // The header line ends with LF or CRLF: a key copied from Windows is a key all the same.
        let header = &rest[start..];
        let header_end = [header.find("-----\n"), header.find("-----\r\n")]
            .into_iter()
            .flatten()
            .min()
            .map(|i| start + i);
        let is_private = header_end.is_some_and(|end| rest[start..end].contains("PRIVATE KEY"));
        if !is_private {
            out.push_str(&rest[..start + 11]);
            rest = &rest[start + 11..];
            continue;
        }
        out.push_str(&rest[..start]);
        out.push_str(REDACTED);
        // Up to the END line, or the end of the text when it is cut off.
        rest = match rest[start..].find("-----END ") {
            Some(end) => {
                let after = start + end + 9;
                match rest[after..].find("-----") {
                    Some(close) => &rest[after + close + 5..],
                    None => "",
                }
            }
            None => "",
        };
    }
    out.push_str(rest);
    out
}

// ---- The old steps as ranges of the text each one read, to follow the bytes.

/// The ranges `redact_pem` replaced in `text`, computed by its own loop.
fn old_pem_ranges(text: &str) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut base = 0;
    let mut rest = text;
    while let Some(start) = rest.find("-----BEGIN ") {
        let header = &rest[start..];
        let header_end = [header.find("-----\n"), header.find("-----\r\n")]
            .into_iter()
            .flatten()
            .min()
            .map(|i| start + i);
        let is_private = header_end.is_some_and(|end| rest[start..end].contains("PRIVATE KEY"));
        if !is_private {
            base += start + 11;
            rest = &rest[start + 11..];
            continue;
        }
        let end = match rest[start..].find("-----END ") {
            Some(end) => {
                let after = start + end + 9;
                match rest[after..].find("-----") {
                    Some(close) => after + close + 5,
                    None => rest.len(),
                }
            }
            None => rest.len(),
        };
        found.push(base + start..base + end);
        base += end;
        rest = &rest[end..];
    }
    found
}

/// The ranges one prefix's pass of the old `redact` replaced in `text`.
fn old_prefix_ranges(text: &str, prefix: &str, min: usize) -> Vec<Range<usize>> {
    let mut found = Vec::new();
    let mut base = 0;
    let mut rest = text;
    while let Some(at) = rest.find(prefix) {
        let body_start = at + prefix.len();
        let body_len = rest[body_start..]
            .char_indices()
            .find(|(_, c)| !is_token_char(*c))
            .map_or(rest.len() - body_start, |(i, _)| i);
        if body_len >= min {
            found.push(base + at..base + body_start + body_len);
        }
        base += body_start + body_len;
        rest = &rest[body_start + body_len..];
    }
    found
}

/// A text being masked: pieces of the original, or a label.
#[derive(Clone, Debug, PartialEq)]
enum Piece {
    Original(Range<usize>),
    Label,
}

#[derive(Clone)]
struct Tracked<'a> {
    original: &'a str,
    pieces: Vec<Piece>,
}

impl<'a> Tracked<'a> {
    fn new(original: &'a str) -> Self {
        Self {
            original,
            pieces: vec![Piece::Original(0..original.len())],
        }
    }

    fn text(&self) -> String {
        self.pieces
            .iter()
            .map(|piece| match piece {
                Piece::Original(range) => &self.original[range.clone()],
                Piece::Label => REDACTED,
            })
            .collect()
    }

    /// Replaces `ranges` (sorted, apart, in coordinates of [`Self::text`]) by one label each.
    fn apply(&self, ranges: &[Range<usize>]) -> Self {
        let mut pieces = Vec::new();
        let mut labelled = vec![false; ranges.len()];
        let mut at = 0;
        let mut next = 0;
        for piece in &self.pieces {
            let len = match piece {
                Piece::Original(range) => range.len(),
                Piece::Label => REDACTED.len(),
            };
            let (start, end) = (at, at + len);
            let mut cur = start;
            while cur < end {
                while next < ranges.len() && ranges[next].end <= cur {
                    next += 1;
                }
                if next < ranges.len() && ranges[next].start <= cur {
                    if !labelled[next] {
                        pieces.push(Piece::Label);
                        labelled[next] = true;
                    }
                    cur = ranges[next].end.min(end);
                } else {
                    let stop = ranges.get(next).map_or(end, |r| r.start.min(end));
                    match piece {
                        Piece::Original(range) => pieces.push(Piece::Original(
                            range.start + cur - start..range.start + stop - start,
                        )),
                        Piece::Label => pieces.push(Piece::Label),
                    }
                    cur = stop;
                }
            }
            at = end;
        }
        Self {
            original: self.original,
            pieces,
        }
    }

    /// Which original bytes no longer show.
    fn hidden(&self) -> Vec<bool> {
        let mut hidden = vec![true; self.original.len()];
        for piece in &self.pieces {
            if let Piece::Original(range) = piece {
                hidden[range.clone()].iter_mut().for_each(|b| *b = false);
            }
        }
        hidden
    }

    fn old_redact(&self) -> Self {
        let mut out = self.apply(&old_pem_ranges(&self.text()));
        for (prefix, min) in PREFIXES {
            out = out.apply(&old_prefix_ranges(&out.text(), prefix, *min));
        }
        out
    }

    fn old_mask(&self, values: &SecretValues) -> Self {
        let text = self.text();
        let ranges: Vec<_> = values
            .automaton
            .iter()
            .flat_map(|a| a.find_iter(&text))
            .map(|m| m.range())
            .collect();
        self.apply(&ranges)
    }

    fn new_redact(&self) -> Self {
        self.apply(&redact::ranges(&self.text()))
    }

    fn new_sanitize(&self, registries: &[&SecretValues]) -> Self {
        let text = self.text();
        let out = self.apply(&sanitize_ranges(registries, &text).0);
        assert_eq!(out.text(), sanitize_all(registries, &text).text, "{text:?}");
        out
    }
}

/// Every byte `old` hides, `new` hides: the list of those it shows.
fn shown_again(old: &Tracked, new: &Tracked) -> Vec<usize> {
    let (old, new) = (old.hidden(), new.hidden());
    (0..old.len()).filter(|&i| old[i] && !new[i]).collect()
}

/// Two values of the worker overlap (`…+Hn8`, `Hn8/…`); one of the coordinator's
/// overlaps a worker's (`Ua6-…`), another looks like a PEM delimiter.
const WORKER: &[&str] = &[
    "Fk3dQ9xLm2Vb7RtYp4Zw+Hn8",
    "Hn8/Jc5sKe1Ua6",
    "Zx9-s3cr3t-Value-0123",
    "Zx9-Q7h2p",
];
const COORDINATOR: &[&str] = &[
    "Ua6-coordinator-Tail9",
    "Q7h2p-Kx7-Wr1-tokenVal",
    "-----BEGIN Ab9Cd8",
];

fn registry(values: &[&str]) -> SecretValues {
    SecretValues::new(&[(
        ".env".into(),
        values.iter().map(|v| (*v).to_owned()).collect(),
    )])
}

/// The texts of the review, then every sequence of up to three fragments, then
/// longer ones drawn by a fixed generator.
fn inputs() -> Vec<String> {
    let mut inputs: Vec<String> = [
        "sk-ant-abcdefghijklmnopBearer Bearer AbCdEfGhIjKlMnOpQrSt",
        "Authorization: Bearer Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6",
        "Bearer Zx9-s3cr3t-Value-0123Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6 end",
        "Bearer XyPreZx9-s3cr3t-Value-0123PostQz end",
        "Bearer Zx9-Q7h2p.",
        "Bearer XyPre123456789Bearer ",
        "-----BEGIN Ab9Cd8 -----BEGIN Ab9Cd8 -----BEGIN RSA PRIVATE KEY-----\nMIIE\n",
        "x Bearer abcghp_abcdefghijklmnopqrstuvwxyz0123456789 y",
    ]
    .map(String::from)
    .to_vec();
    let fragments: Vec<&str> = [
        "sk-ant-",
        "sk-",
        "ghp_",
        "Bearer ",
        "AKIA",
        "xoxb-",
        "Bearer",
        "Xy",
        "abcdefghijklmnopqrstu",
        "-----BEGIN RSA PRIVATE KEY-----\n",
        "-----END RSA PRIVATE KEY-----",
        " ",
        "+",
        "/",
        "\n",
        ".",
        "é",
    ]
    .into_iter()
    .chain(WORKER.iter().copied())
    .chain(COORDINATOR.iter().copied())
    .collect();
    let n = fragments.len();
    for a in 0..n {
        inputs.push(fragments[a].into());
        for b in 0..n {
            inputs.push(format!("{}{}", fragments[a], fragments[b]));
            for c in 0..n {
                inputs.push(format!("{}{}{}", fragments[a], fragments[b], fragments[c]));
            }
        }
    }
    let mut seed: u64 = 0x5eed_2026_1129;
    for _ in 0..20_000 {
        let mut text = String::new();
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        for _ in 0..4 + (seed >> 60) as usize {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            text.push_str(fragments[(seed >> 33) as usize % n]);
        }
        inputs.push(text);
    }
    inputs
}

#[test]
fn no_input_shows_a_byte_the_old_chains_hid() {
    let worker = registry(WORKER);
    let coordinator = registry(COORDINATOR);
    let both = [&worker, &coordinator];
    let inputs = inputs();
    let mut regressions = Vec::new();
    for text in &inputs {
        let start = Tracked::new(text);
        // The tracked old redaction is the old redaction, byte for byte.
        assert_eq!(start.old_redact().text(), old_redact(text), "{text:?}");
        // `mask` is the old masking, unchanged.
        assert_eq!(
            worker.mask(text).map(|(t, h)| (t, h.len())),
            Some(old_masked(&worker, text.clone())).filter(|(_, h)| *h > 0),
            "{text:?}"
        );
        let chains: [(&str, Tracked, Tracked); 7] = [
            ("redaction alone", start.old_redact(), start.new_redact()),
            (
                "redaction then mask (web, host, agents, card, memory)",
                start.old_redact().old_mask(&worker),
                start.new_sanitize(&[&worker]),
            ),
            (
                "mask then redaction (cell, messages, questions)",
                start.old_mask(&worker).old_redact(),
                start.new_sanitize(&[&worker]),
            ),
            (
                "record, then the journal",
                start.old_mask(&worker).old_redact(),
                start.new_sanitize(&[&worker]).new_redact(),
            ),
            (
                "worker result, the coordinator, its record, the journal",
                start
                    .old_mask(&worker)
                    .old_redact()
                    .old_mask(&coordinator)
                    .old_mask(&coordinator)
                    .old_redact(),
                start
                    .new_sanitize(&both)
                    .new_sanitize(&[&coordinator])
                    .new_sanitize(&[&coordinator])
                    .new_redact(),
            ),
            (
                "mail: sender, recipient's record, sender's record, journal",
                start
                    .old_mask(&worker)
                    .old_redact()
                    .old_mask(&coordinator)
                    .old_redact()
                    .old_mask(&worker)
                    .old_redact(),
                start
                    .new_sanitize(&both)
                    .new_sanitize(&[&coordinator])
                    .new_redact()
                    .new_sanitize(&[&worker])
                    .new_redact(),
            ),
            (
                "finished mail: the worker's mask, the coordinator's record",
                start.old_mask(&worker).old_mask(&coordinator).old_redact(),
                start
                    .new_sanitize(&both)
                    .new_sanitize(&[&coordinator])
                    .new_redact(),
            ),
        ];
        for (chain, old, new) in chains {
            let shown = shown_again(&old, &new);
            if !shown.is_empty() {
                regressions.push(format!("{chain}: {text:?} shows bytes {shown:?}"));
            }
        }
    }
    println!("{} inputs, 7 chains each", inputs.len());
    assert!(
        regressions.is_empty(),
        "{}",
        regressions[..regressions.len().min(20)].join("\n")
    );
}

/// The old stream, verbatim but for the masking, which is the old one too.
#[derive(Default)]
struct OldStream {
    pending: [String; 2],
}

impl OldStream {
    fn push(&mut self, values: &SecretValues, stream: usize, chunk: &str) -> (String, usize) {
        if values.is_empty() && self.pending[stream].is_empty() {
            return (chunk.to_owned(), 0);
        }
        let mut buffer = std::mem::take(&mut self.pending[stream]);
        buffer.push_str(chunk);
        let ready = old_ready_end(values, &buffer);
        self.pending[stream] = buffer.split_off(ready);
        old_masked(values, buffer)
    }

    fn finish(&mut self, values: &SecretValues) -> Vec<(usize, String, usize)> {
        let mut out = Vec::new();
        for (stream, pending) in self.pending.iter_mut().enumerate() {
            if !pending.is_empty() {
                let (text, hits) = old_masked(values, std::mem::take(pending));
                out.push((stream, text, hits));
            }
        }
        out
    }
}

/// The old `mask`, verbatim, but for the count of hits returned.
fn old_masked(values: &SecretValues, text: String) -> (String, usize) {
    let Some(automaton) = values.automaton.as_ref() else {
        return (text, 0);
    };
    let mut out = String::new();
    let mut hits = Vec::new();
    let mut last = 0;
    for found in automaton.find_iter(&text) {
        out.push_str(&text[last..found.start()]);
        out.push_str(REDACTED);
        last = found.end();
        values.add_hit(&mut hits, found.pattern().as_usize());
    }
    if hits.is_empty() {
        return (text, 0);
    }
    out.push_str(&text[last..]);
    (out, hits.len())
}

fn old_ready_end(values: &SecretValues, buffer: &str) -> usize {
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

/// The stream publishes, holds back and reports as it did before the union:
/// the same text and the same hits for each chunk, at every cut, on both streams.
#[test]
fn the_stream_is_the_old_stream() {
    let values = registry(WORKER);
    let empty = SecretValues::default();
    let texts = [
        "Working",
        "Authorization: Bearer Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/x\nnext\n",
        "Bearer XyPreZx9-s3cr3t-Value-0123PostQz end\n",
        "Bearer Zx9-Q7h2p.",
        "Bearer XyPre123456789Bearer ",
        "ghp_ g Zx9-s3cr3t-Value-0123",
    ];
    for values in [&values, &empty] {
        for text in texts {
            for cut in (0..=text.len()).filter(|&c| text.is_char_boundary(c)) {
                let mut old = OldStream::default();
                let mut new = StreamMasker::default();
                // stdout gets the first part, stderr `Warning\n`, stdout the rest.
                let steps = [(0, &text[..cut]), (1, "Warning\n"), (0, &text[cut..])];
                for (stream, chunk) in steps {
                    let (old_text, old_hits) = old.push(values, stream, chunk);
                    let (new_text, new_hits) = new.push(values, stream, chunk);
                    assert_eq!(
                        (old_text, old_hits),
                        (new_text, new_hits.len()),
                        "{text:?} at {cut}"
                    );
                }
                let old_end = old.finish(values);
                let new_end: Vec<_> = new
                    .finish(values)
                    .into_iter()
                    .map(|(s, t, h)| (s, t, h.len()))
                    .collect();
                assert_eq!(old_end, new_end, "{text:?} at {cut}");
            }
            assert_eq!(
                stream::ready_end(values, text),
                old_ready_end(values, text),
                "{text:?}"
            );
        }
    }
}
