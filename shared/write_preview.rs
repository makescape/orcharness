//! What an approval shows of a file about to be written: one unified hunk, bounded. Compiled into
//! the Kernel (`harness/write_diff.rs`) and into Orcharness Bash (`daemon/roots.rs`).
use std::fmt::Write as _;

/// The largest version of a file that is compared.
pub const INPUT_LIMIT: usize = 256 * 1024;
/// The longest diff a card carries.
pub const OUTPUT_LIMIT: usize = 64 * 1024;

/// One replacement hunk with up to three lines of unchanged context at either end.
/// One pass over each end keeps a completely rewritten file cheap to compare.
pub fn unified(before: &str, after: &str) -> String {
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
