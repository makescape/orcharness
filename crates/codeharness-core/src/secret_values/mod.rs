//! Secret values known by their file (DEV-ESC-84): the redaction of
//! `codeharness-store` knows token formats only, so a secret of the task's folder
//! encoded in base64, in hexadecimal or reversed got past it. Codeharness reads the
//! files marked secret of the task's folder ([`crate::taint::is_secret_path`],
//! read by `harness/secrets.rs`) and masks each of their values in every form
//! it may take ([`forms`]) in what reaches the model and the journal.
//!
//! - [`parse`]: the values of a file, by its kind, and what is too banal to mask
//! - [`forms`]: as is, reversed, hex, base64 at its three alignments, URL, JSON
//! - [`stream`]: the same over a cell's output, chunk by chunk
//!
//! The values live in the harness's memory only: never journaled, never in an
//! error. What is journaled of a match is its file and its form ([`Hit`]).
pub mod forms;
pub mod parse;
pub mod stream;

pub use forms::Form;
pub use stream::StreamMasker;

use aho_corasick::{AhoCorasick, MatchKind};
use codeharness_store::redact::REDACTED;
use serde_json::Value;

/// A match: the file the value comes from and the form it was found in.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Hit {
    pub file: String,
    pub form: Form,
}

/// The values of a task's secret files, ready to mask.
#[derive(Default)]
pub struct SecretValues {
    automaton: Option<AhoCorasick>,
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

impl SecretValues {
    /// `found`: each file (relative path) with its values.
    pub fn new(found: &[(String, Vec<String>)]) -> Self {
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
        let automaton = (!texts.is_empty())
            .then(|| {
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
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
            patterns,
            files: found.iter().map(|(file, _)| file.clone()).collect(),
            sorted: texts,
            first_bytes,
            longest,
            values,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.automaton.is_none()
    }

    /// How many values are masked, for the journal.
    pub fn len(&self) -> usize {
        self.values
    }

    /// `text` with every value masked, and what was found; `None` when nothing was.
    pub fn mask(&self, text: &str) -> Option<(String, Vec<Hit>)> {
        let automaton = self.automaton.as_ref()?;
        let mut out = String::new();
        let mut hits = Vec::new();
        let mut last = 0;
        for found in automaton.find_iter(text) {
            out.push_str(&text[last..found.start()]);
            out.push_str(REDACTED);
            last = found.end();
            self.add_hit(&mut hits, found.pattern().as_usize());
        }
        if hits.is_empty() {
            return None;
        }
        out.push_str(&text[last..]);
        Some((out, hits))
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

    #[test]
    fn the_debug_output_holds_no_value() {
        let shown = format!("{:?}", values());
        assert!(!shown.contains(VALUE) && shown.contains(".env"), "{shown}");
    }

    /// Measured with `cargo test --release -p codeharness-core masking_a_megabyte -- --nocapture`.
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
    }
}
