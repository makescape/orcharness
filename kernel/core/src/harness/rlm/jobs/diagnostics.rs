//! Select build diagnostics from the already masked job window, before the ordinary tail cut.
use serde_json::{json, Value};
use std::collections::BTreeMap;

/// Keep the same display allowance as a tail. A single verbose error should not
/// crowd every other file out. Never infer the exit status from a diagnostic.
const MAX_BYTES: usize = 16 * 1024;
const MAX_LINE: usize = 1024;

pub(super) fn select(log: &str, limit: usize, lost: bool, mut status: Value) -> Value {
    // Eviction can split a line, including its file name. A masked prefix is
    // not the beginning of a new source location either.
    let log = if lost {
        log.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        log
    };
    let mut groups = BTreeMap::<&str, Vec<String>>::new();
    let mut remaining = MAX_BYTES - 2;
    let mut shown = 0;
    let mut clipped = false;
    // Prefer errors even if a compiler printed hundreds of warnings first.
    for warnings in [false, true] {
        let mut lines = log.lines().map(str::trim).peekable();
        while let Some(line) = lines.next() {
            let Some(warning) = severity(line) else {
                continue;
            };
            if warning != warnings {
                continue;
            }
            let arrow = lines.peek().and_then(|next| next.strip_prefix("--> "));
            let source = arrow.unwrap_or(line);
            let path = file(source).unwrap_or("(other)");
            let path = if path.len() > 256 {
                clipped = true;
                "(other)"
            } else {
                path
            };
            let mut item = line[..line.floor_char_boundary(MAX_LINE)].to_owned();
            clipped |= item.len() < line.len();
            if let Some(location) = arrow {
                item.push_str(" --> ");
                item.push_str(&location[..location.floor_char_boundary(320)]);
                clipped |= location.len() > 320;
            }
            let entries = groups.get(path);
            if entries.is_some_and(|items| items.contains(&item)) {
                continue;
            }
            // Count escaped strings and JSON punctuation, including file names.
            let size = json!(item).to_string().len()
                + 1
                + if entries.is_none() {
                    json!(path).to_string().len() + 4
                } else {
                    0
                };
            if shown == limit || size > remaining {
                clipped = true;
                break;
            }
            groups.entry(path).or_default().push(item);
            remaining -= size;
            shown += 1;
        }
    }
    status["byFile"] = json!(groups);
    status["captureTruncated"] = json!(lost);
    status["truncated"] = json!(lost || clipped);
    status
}

/// Common compiler forms include error[E0308], error TS2304 and fatal error.
fn severity(line: &str) -> Option<bool> {
    for word in line.split(|c: char| !c.is_ascii_alphanumeric()) {
        if word.eq_ignore_ascii_case("warning") {
            return Some(true);
        }
        if ["error", "failed", "fatal", "panic"]
            .iter()
            .any(|s| word.eq_ignore_ascii_case(s))
        {
            return Some(false);
        }
    }
    None
}

fn file(line: &str) -> Option<&str> {
    // file:line:column and file(line,column), including paths containing spaces.
    line.match_indices([':', '(']).find_map(|(i, sep)| {
        let rest = &line[i + sep.len()..];
        (i != 0 && rest.as_bytes().first()?.is_ascii_digit()).then_some(line[..i].trim())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_mode_finds_early_errors_and_preserves_a_failed_exit() {
        let log = format!(
            "{}src/a.ts(2,7): error TS2345: bad argument\n\
             src/a.ts(2,7): error TS2345: bad argument\n\
             error[E0308]: mismatched types\n  --> src/lib.rs:3:7\n{}",
            "warning: noisy\n".repeat(220),
            "compiling dependency\n".repeat(900)
        );
        let result = select(&log, 2, false, json!({"status":"failed", "exitCode":2}));
        assert_eq!(result["exitCode"], 2);
        assert_eq!(result["byFile"]["src/a.ts"].as_array().unwrap().len(), 1);
        assert_eq!(
            result["byFile"]["src/lib.rs"][0],
            "error[E0308]: mismatched types --> src/lib.rs:3:7"
        );
        assert_eq!(result["truncated"], true);
        assert_eq!(result["captureTruncated"], false);
    }

    #[test]
    fn code_mode_preserves_masking_eviction_and_nonfinal_status() {
        use super::super::{tail_text, Captured, SecretValues, OUTPUT_LIMIT};
        let values = SecretValues::new(&[("test".into(), vec!["local-fixture-value".into()])]);
        let mut captured = Captured::default();
        captured.push(&" ".repeat(OUTPUT_LIMIT));
        captured.push("error: fragment\na.c:1:2: error: local-fixture-value\nerror: partial");
        let (text, hits, _) = tail_text(&values, &captured.text, false, captured.truncated, false);
        assert!(!hits.is_empty());
        let result = select(&text, 20, captured.truncated, json!({"status":"running"}));
        assert_eq!(result["status"], "running");
        assert_eq!(result["captureTruncated"], true);
        assert!(result["byFile"]["a.c"][0]
            .as_str()
            .unwrap()
            .contains("error"));
        assert!(!result.to_string().contains("local-fixture"));
        assert!(!result.to_string().contains("partial"));
        assert!(!result.to_string().contains("fragment"));
    }

    #[test]
    fn code_mode_bounds_unicode_and_keeps_empty_failures() {
        let many = (1..200)
            .map(|i| format!("a.c:{i}:2: error: {}\n", "é".repeat(800)))
            .collect::<String>();
        let result = select(&many, 200, false, json!({}));
        assert_eq!(result["truncated"], true);
        assert!(result["byFile"]["a.c"].as_array().unwrap().len() < 20);
        assert!(result["byFile"].to_string().len() <= MAX_BYTES);
        let result = select("no matches", 1, false, json!({"status":"timed_out"}));
        assert_eq!(result["byFile"], json!({}));
        assert_eq!(result["status"], "timed_out");
    }
}
