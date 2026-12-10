//! The diff a write card shows: one unified hunk between the file on disk and what the model
//! would write, both bounded so a card stays small.
use super::fs::read_package_file;
use crate::permissions::CardWriteDiff;
use serde_json::Value;
use std::fmt::Write as _;
use std::io::ErrorKind;
use std::path::Path;

const INPUT_LIMIT: usize = 256 * 1024;
const OUTPUT_LIMIT: usize = 64 * 1024;

pub(super) fn preview(
    root: &Path,
    input: &Value,
    sanitize: &impl Fn(&str) -> String,
) -> CardWriteDiff {
    let (Some(path), Some(after)) = (input["path"].as_str(), input["text"].as_str()) else {
        return CardWriteDiff::Unavailable { truncated: false };
    };
    let before = match read_package_file(root, path, INPUT_LIMIT as u64) {
        Ok((bytes, false)) => bytes,
        Ok((_, true)) => return CardWriteDiff::Unavailable { truncated: true },
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(_) => return CardWriteDiff::Unavailable { truncated: false },
    };
    let Ok(before) = std::str::from_utf8(&before) else {
        return CardWriteDiff::Binary;
    };
    if before.contains('\0') || after.contains('\0') {
        return CardWriteDiff::Binary;
    }
    if after.len() > INPUT_LIMIT {
        return CardWriteDiff::Unavailable { truncated: true };
    }
    let mut diff = unified(&sanitize(before), &sanitize(after));
    let truncated = diff.len() > OUTPUT_LIMIT;
    if truncated {
        diff.truncate(diff.floor_char_boundary(OUTPUT_LIMIT));
    }
    CardWriteDiff::Text { diff, truncated }
}

/// One replacement hunk with up to three lines of unchanged context at either end.
/// One pass over each end keeps a completely rewritten file cheap to compare.
fn unified(before: &str, after: &str) -> String {
    if before == after {
        return String::new();
    }
    let before: Vec<_> = before.split_inclusive('\n').collect();
    let after: Vec<_> = after.split_inclusive('\n').collect();
    let prefix = before
        .iter()
        .zip(&after)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = before[prefix..]
        .iter()
        .rev()
        .zip(after[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let first = prefix.saturating_sub(3);
    let context = suffix.min(3);
    let old_end = before.len() - suffix;
    let new_end = after.len() - suffix;
    let old_size = old_end + context - first;
    let new_size = new_end + context - first;
    let old_start = first + usize::from(old_size != 0);
    let new_start = first + usize::from(new_size != 0);
    let mut diff =
        format!("--- before\n+++ after\n@@ -{old_start},{old_size} +{new_start},{new_size} @@\n");
    for (marker, lines) in [
        (' ', &before[first..prefix]),
        ('-', &before[prefix..old_end]),
        ('+', &after[prefix..new_end]),
        (' ', &before[old_end..old_end + context]),
    ] {
        for line in lines {
            let _ = write!(diff, "{marker}{line}");
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
    diff
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn preview_masks_text_and_classifies_binary_and_oversized_writes() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("notes");
        let input = |text: &str| json!({"path":"notes","text":text});
        let mask = |text: &str| text.replace("a-private-value", "[REDACTED]");
        std::fs::write(&file, "old a-private-value\n").unwrap();
        let CardWriteDiff::Text {
            diff,
            truncated: false,
        } = preview(root.path(), &input("new a-private-value\n"), &mask)
        else {
            panic!("expected a text diff");
        };
        assert_eq!(
            diff,
            "--- before\n+++ after\n@@ -1,1 +1,1 @@\n-old [REDACTED]\n+new [REDACTED]\n"
        );
        assert!(matches!(
            preview(root.path(), &input(&"x".repeat(OUTPUT_LIMIT)), &mask),
            CardWriteDiff::Text {
                truncated: true,
                ..
            }
        ));
        assert!(matches!(
            preview(root.path(), &input(&"x".repeat(INPUT_LIMIT + 1)), &mask),
            CardWriteDiff::Unavailable { truncated: true }
        ));
        std::fs::write(&file, b"binary\0").unwrap();
        assert!(matches!(
            preview(root.path(), &input("new"), &mask),
            CardWriteDiff::Binary
        ));
    }
}
