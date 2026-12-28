//! Secret values known by their file (DEV-ESC-84): the redaction of
//! `orcharness-kernel-store` knows token formats only, so a secret of the task's folder
//! encoded in base64, in hexadecimal or reversed got past it. Orcharness reads the
//! files marked secret of the task's folder ([`crate::taint::is_secret_path`],
//! read by `harness/secrets.rs`) and masks each of their values in every form
//! it may take ([`forms`]) in what reaches the model and the journal.
//!
//! - [`parse`]: the values of a file, by its kind, and what is too banal to mask
//! - [`forms`]: as is, reversed, hex, base64 at its three alignments, URL, JSON
//! - [`stream`]: the same over a cell's output, chunk by chunk
//! - [`deltas`]: the same over the text a model streams, before the window shows it
//! - [`SecretValues::sanitize`]: the redaction of known formats and this masking in one
//!   pass, over the union of their ranges in the original text
//!
//! The values live in the harness's memory only: never journaled, never in an
//! error. What is journaled of a match is its file and its form ([`Hit`]).
pub mod deltas;
pub mod forms;
pub mod parse;
pub mod stream;

#[cfg(test)]
mod differential;

pub use forms::Form;
pub use stream::StreamMasker;

use aho_corasick::{AhoCorasick, MatchKind};
use orcharness_kernel_store::redact;
use serde_json::Value;
use std::ops::Range;

/// A match: the file the value comes from and the form it was found in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hit {
    /// File or source label associated with the masked value.
    pub file: String,
    /// Representation of the value found in the output.
    pub form: Form,
}

/// What [`SecretValues::sanitize`] made of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sanitized {
    /// The text with its tokens of a known format and its known values masked.
    pub text: String,
    /// Whether the redaction found a known format in the text as it was: what
    /// [`crate::taint::holds_secret`] says of it.
    pub redacted: bool,
    /// The known values found, each once.
    pub hits: Vec<Hit>,
}

/// What [`SecretValues::sanitize_value`] found in the strings of a JSON value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// Whether a string contained a secret matching a generic redaction rule.
    pub redacted: bool,
    /// Deduplicated known secret matches found among the strings.
    pub hits: Vec<Hit>,
}

/// The values of a task's secret files, ready to mask.
#[derive(Default)]
pub struct SecretValues {
    automaton: Option<AhoCorasick>,
    /// The same patterns, every match reported, overlapping ones too: what the
    /// masking covers ([`Self::known`]).
    overlapping: Option<AhoCorasick>,
    /// Per pattern of the automaton: the index of its file in `files`, its form.
    patterns: Vec<(usize, Form)>,
    files: Vec<String>,
    /// Every pattern, sorted: for the start of a value cut at the end of a chunk.
    sorted: Vec<String>,
    /// Whether a pattern starts with this byte, the quick test before `sorted`.
    first_bytes: Vec<bool>,
    longest: usize,
    values: usize,
}

impl std::fmt::Debug for SecretValues {
    /// Never the values, nor their forms.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretValues")
            .field("files", &self.files)
            .field("values", &self.values)
            .finish()
    }
}

// Opt in only on machines running disposable scenarios. No environment
// names or values come from the worktree or a harness request.
fn local_identity() -> Vec<String> {
    if std::env::var("ORCHARNESS_MASK_HOST").as_deref() != Ok("1") {
        return Vec::new();
    }
    let mut values: Vec<String> = [
        "HOME",
        "USERPROFILE",
        "LOGNAME",
        "USER",
        "USERNAME",
        "NAME",
        "EMAIL",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_COMMITTER_NAME",
        "GIT_COMMITTER_EMAIL",
    ]
    .into_iter()
    .filter_map(|key| std::env::var(key).ok())
    .filter(|s| !s.trim().is_empty() && s != "/")
    .collect();
    // A login can occur inside the home folder and the email address.
    values.sort_unstable_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    values.dedup();
    values
}

impl SecretValues {
    /// `found`: each file (relative path) with its values.
    pub fn new(found: &[(String, Vec<String>)]) -> Self {
        Self::build(found, &[])
    }

    /// Also mask host identifiers in every cell, including one run before
    /// any secret file has been read. The identity itself stays in memory.
    pub(crate) fn for_task(found: &[(String, Vec<String>)]) -> Self {
        Self::build(found, &local_identity())
    }

    fn build(found: &[(String, Vec<String>)], host: &[String]) -> Self {
        let mut texts: Vec<String> = Vec::new();
        let mut patterns = Vec::new();
        let mut values = 0;
        for (index, (_, file_values)) in found.iter().enumerate() {
            values += file_values.len();
            for value in file_values {
                for (form, text) in forms::forms(value) {
                    patterns.push((index, form));
                    texts.push(text);
                }
            }
        }
        let mut files: Vec<_> = found.iter().map(|(file, _)| file.clone()).collect();
        if !host.is_empty() {
            let index = files.len();
            files.push("ORCHARNESS_MASK_HOST".into());
            for value in host {
                // A short login can be smaller than the minimum for a
                // secret discovered in a file. It is an explicit literal.
                patterns.push((index, Form::Raw));
                texts.push(value.clone());
                let escaped = serde_json::Value::String(value.clone()).to_string();
                let escaped = &escaped[1..escaped.len() - 1];
                if escaped != value {
                    patterns.push((index, Form::Json));
                    texts.push(escaped.to_owned());
                }
            }
            values += host.len();
        }
        let automaton = (!texts.is_empty())
            .then(|| {
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&texts)
                    .ok()
            })
            .flatten();
        let overlapping = (!texts.is_empty())
            .then(|| {
                AhoCorasick::builder()
                    .match_kind(MatchKind::Standard)
                    .build(&texts)
                    .ok()
            })
            .flatten();
        let longest = texts.iter().map(String::len).max().unwrap_or(0);
        let mut first_bytes = vec![false; 256];
        for text in &texts {
            first_bytes[usize::from(text.as_bytes()[0])] = true;
        }
        texts.sort();
        texts.dedup();
        Self {
            automaton,
            overlapping,
            patterns,
            files,
            sorted: texts,
            first_bytes,
            longest,
            values,
        }
    }

    /// Whether no known secret values are loaded into the masker.
    pub fn is_empty(&self) -> bool {
        self.automaton.is_none()
    }

    /// How many values are masked, for the journal.
    pub fn len(&self) -> usize {
        self.values
    }

    /// `text` with every value masked, and what was found; `None` when nothing was.
    /// The values alone, leftmost and longest first, as before the union: the
    /// output stream and the places that hand their text to no redaction keep it.
    /// Where a redaction follows, [`Self::sanitize`] masks both at once.
    pub fn mask(&self, text: &str) -> Option<(String, Vec<Hit>)> {
        let automaton = self.automaton.as_ref()?;
        let mut out = String::new();
        let mut hits = Vec::new();
        let mut last = 0;
        for found in automaton.find_iter(text) {
            out.push_str(&text[last..found.start()]);
            out.push_str(redact::REDACTED);
            last = found.end();
            self.add_hit(&mut hits, found.pattern().as_usize());
        }
        if hits.is_empty() {
            return None;
        }
        out.push_str(&text[last..]);
        Some((out, hits))
    }

    /// The redaction of known formats and the masking of known values in one
    /// pass: both sets of ranges are found in `text` as it is and their union is
    /// masked. One after the other, the first cuts what the second looks for: the
    /// redaction stops a `Bearer ` token at a `+` of a base64 value and leaves the
    /// value's end legible; the masking leaves the two ends of a longer token.
    pub fn sanitize(&self, text: &str) -> Sanitized {
        sanitize_all(&[self], text)
    }

    /// The beginning of a rolling window may contain the suffix of a value
    /// that began before the window. Merge that uncertainty with complete
    /// matches before rendering, so a cut never unmasks an overlapping value.
    pub(crate) fn sanitize_window(&self, text: &str, uncertain: usize) -> Sanitized {
        let (mut ranges, redacted, hits) = sanitize_ranges(&[self], text);
        let end = text.ceil_char_boundary(uncertain.min(text.len()));
        if end > 0 {
            ranges.push(0..end);
        }
        Sanitized {
            text: redact::replace(text, &redact::merge(ranges)),
            hits,
            redacted,
        }
    }

    /// [`Self::sanitize`] over every string of `value`, keys aside.
    pub fn sanitize_value(&self, value: &mut Value) -> Cleaned {
        let mut cleaned = Cleaned::default();
        walk(value, &mut |text| {
            let sanitized = self.sanitize(text);
            if sanitized.redacted || !sanitized.hits.is_empty() {
                *text = sanitized.text;
            }
            cleaned.redacted |= sanitized.redacted;
            merge(&mut cleaned.hits, sanitized.hits);
        });
        cleaned
    }

    /// Adds the ranges of the values found in `text`, and what they are. Leftmost
    /// and longest first, then, when some are found, those that overlap them
    /// without being inside one: two values that share bytes are both masked
    /// whole, and both named.
    fn known(&self, text: &str, ranges: &mut Vec<Range<usize>>, hits: &mut Vec<Hit>) {
        let (Some(automaton), Some(overlapping)) = (&self.automaton, &self.overlapping) else {
            return;
        };
        let mut found = Vec::new();
        for at in automaton.find_iter(text) {
            found.push(at.range());
            self.add_hit(hits, at.pattern().as_usize());
        }
        if found.is_empty() {
            return;
        }
        let leftmost = redact::merge(found.clone());
        for at in overlapping.find_overlapping_iter(text) {
            let range = at.range();
            let around = leftmost.partition_point(|l| l.end < range.end);
            if leftmost.get(around).is_some_and(|l| l.start <= range.start) {
                continue;
            }
            found.push(range);
            self.add_hit(hits, at.pattern().as_usize());
        }
        ranges.extend(found);
    }

    /// What [`Self::mask`] would find in `text`, without masking.
    pub fn find(&self, text: &str) -> Vec<Hit> {
        let mut hits = Vec::new();
        for found in self.automaton.iter().flat_map(|a| a.find_iter(text)) {
            self.add_hit(&mut hits, found.pattern().as_usize());
        }
        hits
    }

    /// What [`Self::find`] would find in bytes that need not be text (a blob a
    /// push would send): every form is plain ASCII or UTF-8, matched byte for byte.
    pub fn find_bytes(&self, bytes: &[u8]) -> Vec<Hit> {
        let mut hits = Vec::new();
        for found in self.automaton.iter().flat_map(|a| a.find_iter(bytes)) {
            self.add_hit(&mut hits, found.pattern().as_usize());
        }
        hits
    }

    /// The patterns found in `bytes`, as numbers of this matcher: one value in one
    /// form each, so two blobs that share a number hold the same value written the
    /// same way. Never the value; [`Self::pattern_hit`] says what a number stands for.
    pub fn find_patterns(&self, bytes: &[u8]) -> Vec<usize> {
        let mut patterns = Vec::new();
        for found in self.automaton.iter().flat_map(|a| a.find_iter(bytes)) {
            let pattern = found.pattern().as_usize();
            if !patterns.contains(&pattern) {
                patterns.push(pattern);
            }
        }
        patterns
    }

    /// The file and the form of a pattern [`Self::find_patterns`] returned.
    pub fn pattern_hit(&self, pattern: usize) -> Option<Hit> {
        let (file, form) = *self.patterns.get(pattern)?;
        Some(Hit {
            file: self.files[file].clone(),
            form,
        })
    }

    /// The longest form in bytes: a value cut between two chunks is found when
    /// the next chunk starts with the previous one's last `longest() - 1` bytes.
    pub fn longest(&self) -> usize {
        self.longest
    }

    /// Masks every string of `value`, keys aside.
    pub fn mask_value(&self, value: &mut Value) -> Vec<Hit> {
        let mut hits = Vec::new();
        if !self.is_empty() {
            walk(value, &mut |text| {
                if let Some((masked, found)) = self.mask(text) {
                    *text = masked;
                    merge(&mut hits, found);
                }
            });
        }
        hits
    }

    /// What [`Self::mask_value`] would find in `value`, without masking.
    pub fn find_in_value(&self, value: &Value) -> Vec<Hit> {
        let mut hits = Vec::new();
        if !self.is_empty() {
            read(value, &mut |text| merge(&mut hits, self.find(text)));
        }
        hits
    }

    fn add_hit(&self, hits: &mut Vec<Hit>, pattern: usize) {
        let (file, form) = self.patterns[pattern];
        let hit = Hit {
            file: self.files[file].clone(),
            form,
        };
        if !hits.contains(&hit) {
            hits.push(hit);
        }
    }

    /// Whether `tail` (the end of a chunk) is the start of some form of a value.
    fn starts_a_form(&self, tail: &str) -> bool {
        let Some(&first) = tail.as_bytes().first() else {
            return false;
        };
        if !self.first_bytes[usize::from(first)] {
            return false;
        }
        // The first pattern not below `tail` is the one that starts with it, if any.
        let at = self.sorted.partition_point(|p| p.as_str() < tail);
        self.sorted.get(at).is_some_and(|p| p.starts_with(tail))
    }
}

/// [`SecretValues::sanitize`] with the values of several registries (a worker's and
/// its coordinator's, a sender's and its recipient's), in one pass: all are found
/// in `text` as it is before any is masked, so that one's mask never cuts another's value.
pub fn sanitize_all(registries: &[&SecretValues], text: &str) -> Sanitized {
    let (ranges, redacted, hits) = sanitize_ranges(registries, text);
    let text = match ranges.is_empty() {
        true => text.to_owned(),
        false => redact::replace(text, &ranges),
    };
    Sanitized {
        text,
        redacted,
        hits,
    }
}

/// What [`sanitize_all`] replaces in `text` (sorted, apart), whether the
/// redaction found something, and the values found.
fn sanitize_ranges(
    registries: &[&SecretValues],
    text: &str,
) -> (Vec<Range<usize>>, bool, Vec<Hit>) {
    let formats = redact::ranges(text);
    let (known, hits) = known_all(registries, text);
    let redacted = !formats.is_empty();
    (redact::merge([known, formats].concat()), redacted, hits)
}

fn known_all(registries: &[&SecretValues], text: &str) -> (Vec<Range<usize>>, Vec<Hit>) {
    let mut ranges = Vec::new();
    let mut hits = Vec::new();
    for values in registries {
        let mut found = Vec::new();
        values.known(text, &mut ranges, &mut found);
        merge(&mut hits, found);
    }
    (ranges, hits)
}

fn walk(value: &mut Value, visit: &mut dyn FnMut(&mut String)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => items.iter_mut().for_each(|item| walk(item, visit)),
        Value::Object(map) => map.values_mut().for_each(|item| walk(item, visit)),
        _ => {}
    }
}

fn read(value: &Value, visit: &mut dyn FnMut(&str)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => items.iter().for_each(|item| read(item, visit)),
        Value::Object(map) => map.values().for_each(|item| read(item, visit)),
        _ => {}
    }
}

/// Adds `found` to `hits`, each once.
pub fn merge(hits: &mut Vec<Hit>, found: Vec<Hit>) {
    for hit in found {
        if !hits.contains(&hit) {
            hits.push(hit);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_store::redact::REDACTED;
    use serde_json::json;

    const VALUE: &str = "Zx9-s3cr3t-Value-0123";

    fn values() -> SecretValues {
        SecretValues::new(&[(".env".into(), vec![VALUE.into()])])
    }

    #[test]
    fn every_form_is_masked_and_named() {
        let values = values();
        let reversed: String = VALUE.chars().rev().collect();
        let hex: String = VALUE.bytes().map(|b| format!("{b:02X}")).collect();
        let text = format!("a {VALUE} b {reversed} c {hex}");
        let (masked, hits) = values.mask(&text).unwrap();
        assert_eq!(masked, format!("a {REDACTED} b {REDACTED} c {REDACTED}"));
        let forms: Vec<Form> = hits.iter().map(|h| h.form).collect();
        assert_eq!(forms, [Form::Raw, Form::Reversed, Form::Hex]);
        assert!(hits.iter().all(|h| h.file == ".env"));
        assert!(values.mask("nothing here").is_none());
        assert!(SecretValues::new(&[]).mask(VALUE).is_none());
    }

    #[test]
    fn json_values_are_masked_string_by_string() {
        let values = values();
        let mut value = json!({ "a": [format!("x{VALUE}"), 1], "b": { "c": "kept" } });
        assert_eq!(values.find_in_value(&value).len(), 1);
        let hits = values.mask_value(&mut value);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            value,
            json!({ "a": [format!("x{REDACTED}"), 1], "b": { "c": "kept" } })
        );
    }

    /// Base64: `+` and `/` end a token of a known format, not the value.
    const BASE64_VALUE: &str = "Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6";

    #[test]
    fn a_known_value_after_a_known_format_is_masked_whole() {
        let values = SecretValues::new(&[(".env".into(), vec![BASE64_VALUE.into()])]);
        let text = format!("Authorization: Bearer {BASE64_VALUE}\nnext");
        let sanitized = values.sanitize(&text);
        assert_eq!(sanitized.text, format!("Authorization: {REDACTED}\nnext"));
        assert!(sanitized.redacted);
        assert_eq!(sanitized.hits.len(), 1);
        // `mask` alone is the old masking: the value, not its token.
        let (masked, _) = values.mask(&text).unwrap();
        assert_eq!(masked, format!("Authorization: Bearer {REDACTED}\nnext"));
    }

    /// Two values that share bytes: both masked whole, both named.
    #[test]
    fn overlapping_values_are_both_masked_and_named() {
        let values = SecretValues::new(&[
            (".env".into(), vec!["Fk3dQ9xLm2Vb7RtYp4Zw+Hn8".into()]),
            ("api/.env".into(), vec!["Hn8/Jc5sKe1Ua6".into()]),
        ]);
        let sanitized =
            values.sanitize("Authorization: Bearer Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6 end");
        assert_eq!(sanitized.text, format!("Authorization: {REDACTED} end"));
        let files: Vec<&str> = sanitized.hits.iter().map(|h| h.file.as_str()).collect();
        assert_eq!(files, [".env", "api/.env"]);
        // Outside any token too.
        let sanitized = values.sanitize("x Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6 y");
        assert_eq!(sanitized.text, format!("x {REDACTED} y"));
        assert_eq!(sanitized.hits.len(), 2);
    }

    /// The values of two registries, found in the text as it is before any is masked.
    #[test]
    fn two_registries_are_one_pass() {
        let worker = SecretValues::new(&[(".env".into(), vec!["Fk3dQ9xLm2Vb7RtYp4Zw+Hn8".into()])]);
        let coordinator = SecretValues::new(&[(".env".into(), vec!["Hn8/Jc5sKe1Ua6".into()])]);
        let text = "Bearer Fk3dQ9xLm2Vb7RtYp4Zw+Hn8/Jc5sKe1Ua6 end";
        let sanitized = sanitize_all(&[&worker, &coordinator], text);
        assert_eq!(sanitized.text, format!("{REDACTED} end"));
        assert_eq!(sanitized.hits.len(), 1, "one file, one form: named once");
        let sanitized = sanitize_all(&[&worker], text);
        assert_eq!(sanitized.text, format!("{REDACTED}/Jc5sKe1Ua6 end"));
    }

    #[test]
    fn a_known_value_inside_a_longer_token_takes_the_whole_token() {
        let values = values();
        let text = format!("Bearer XyPre{VALUE}PostQz end");
        let sanitized = values.sanitize(&text);
        assert_eq!(sanitized.text, format!("{REDACTED} end"));
        assert!(sanitized.redacted && sanitized.hits.len() == 1);
        assert_eq!(
            values.mask(&text).unwrap().0,
            format!("Bearer XyPre{REDACTED}PostQz end")
        );
    }

    #[test]
    fn sanitize_without_a_value_is_the_redaction() {
        let values = values();
        for (text, expected, redacted) in [
            ("nothing here", "nothing here".to_owned(), false),
            (
                "a ghp_abcdefghijklmnopqrstuvwxyz0123456789 b",
                format!("a {REDACTED} b"),
                true,
            ),
            (
                "x -----BEGIN RSA PRIVATE KEY-----\nMIIE\n-----END RSA PRIVATE KEY-----\ny",
                format!("x {REDACTED}\ny"),
                true,
            ),
            // The second `Bearer` is the body of the first candidate, and a prefix.
            (
                "sk-ant-abcdefghijklmnopBearer Bearer AbCdEfGhIjKlMnOpQrSt",
                format!("{REDACTED} {REDACTED}"),
                true,
            ),
            (
                "Bearer short, sk-learn",
                "Bearer short, sk-learn".to_owned(),
                false,
            ),
        ] {
            let sanitized = values.sanitize(text);
            assert_eq!(sanitized.text, expected, "{text:?}");
            assert_eq!(sanitized.redacted, redacted, "{text:?}");
            assert!(sanitized.hits.is_empty());
        }
        let sanitized = SecretValues::default().sanitize(&format!("Bearer {VALUE}xx"));
        assert_eq!(sanitized.text, REDACTED);
        // A value and a token apart: each its own label.
        let text = format!("{VALUE} and sk-ant-api03-AbCdEfGhIjKlMnOpQrSt");
        let sanitized = values.sanitize(&text);
        assert_eq!(sanitized.text, format!("{REDACTED} and {REDACTED}"));
    }

    #[test]
    fn json_values_are_sanitized_string_by_string() {
        let values = SecretValues::new(&[(".env".into(), vec![BASE64_VALUE.into()])]);
        let mut value = json!({ "h": [format!("Bearer {BASE64_VALUE}")], "k": "kept", "n": 1 });
        let found = values.sanitize_value(&mut value);
        assert!(found.redacted && found.hits.len() == 1);
        assert_eq!(value, json!({ "h": [REDACTED], "k": "kept", "n": 1 }));
    }

    #[test]
    fn the_debug_output_holds_no_value() {
        let shown = format!("{:?}", values());
        assert!(!shown.contains(VALUE) && shown.contains(".env"), "{shown}");
    }

    /// Measured with `cargo test --release -p orcharness-kernel-core masking_a_megabyte -- --nocapture`.
    #[test]
    fn masking_a_megabyte_with_twenty_values_stays_cheap() {
        let found: Vec<(String, Vec<String>)> = (0..20)
            .map(|i| {
                (
                    format!(".env.{i}"),
                    vec![format!("Val{i:02}-s3cr3tTokenAbCdEf{i}")],
                )
            })
            .collect();
        let started = std::time::Instant::now();
        let values = SecretValues::new(&found);
        let built = started.elapsed();
        let line = "INFO 2026-11-08 request handled in 12 ms, status=200 path=/api/v1/items\n";
        let mut text = line.repeat(1024 * 1024 / line.len());
        text.push_str(&found[7].1[0]);
        let started = std::time::Instant::now();
        let (masked, hits) = values.mask(&text).unwrap();
        let scanned = started.elapsed();
        let mut stream = StreamMasker::default();
        let started = std::time::Instant::now();
        let mut out = String::new();
        for chunk in text.as_bytes().chunks(4096) {
            out.push_str(
                &stream
                    .push(&values, 0, std::str::from_utf8(chunk).unwrap())
                    .0,
            );
        }
        for (_, rest, _) in stream.finish(&values) {
            out.push_str(&rest);
        }
        let streamed = started.elapsed();
        println!(
            "{} patterns, built in {built:?}; 1 MB masked in {scanned:?}, by 4 KB chunks in {streamed:?}",
            values.patterns.len()
        );
        assert_eq!(hits.len(), 1);
        assert_eq!(out, masked);
        assert!(scanned.as_millis() < 500 && streamed.as_millis() < 1000);

        // A known value that looks like a PEM delimiter, repeated over a megabyte
        // (a job's log): the redaction reads the text once, not once per occurrence.
        let pem = SecretValues::new(&[(".env".into(), vec!["-----BEGIN Ab9Cd8".into()])]);
        let log = "-----BEGIN Ab9Cd8 retry\n".repeat(1024 * 1024 / 24);
        let started = std::time::Instant::now();
        let sanitized = pem.sanitize(&log);
        let spent = started.elapsed();
        println!("1 MB of a PEM-looking value sanitized in {spent:?}");
        assert!(!sanitized.text.contains("Ab9Cd8") && spent.as_millis() < 1000);
    }
}
