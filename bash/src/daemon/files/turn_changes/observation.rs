use super::super::{Dir, MAX_BYTES, MAX_PATH, Root, shown};
use crate::changes::observation::Observation;
use orcharness_rpc::changes::{DiffLine, FileChange};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};

// A failed or partial inventory cannot prove additions or deletions. Smaller
// limits on individual files omit the file on BOTH sides of the comparison.
const MAX_NAMES: usize = 4096;
const MAX_CAPTURE: usize = 8 << 20;
const MAX_FILES: usize = 200;
const MAX_LINES: usize = 20_000;
pub(super) const MAX_RESPONSE: usize = 2 << 20;

#[derive(PartialEq)]
enum Content {
    Text(String),
    Binary([u8; 32]),
    Unavailable,
}

#[derive(Default)]
pub(super) struct Snapshot {
    files: BTreeMap<String, Content>,
    nested: BTreeSet<String>,
    ignored: BTreeSet<String>,
}

impl Snapshot {
    pub(super) fn read(root: &Root, reading: &Observation, before: Option<&Self>) -> Option<Self> {
        let stop = &reading.stopped;
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let dir = root.open().ok()?;
        let (names, ignored) = crate::changes::turn_paths(&root.folder, before.is_none(), reading)?;
        if names.iter().chain(&ignored).filter(|&&b| b == 0).count() > MAX_NAMES {
            return None;
        }
        let mut result = Self::default();
        let mut ignored = ignored
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .peekable();
        while let Some(raw) = ignored.next() {
            if raw.len() > MAX_PATH {
                return None;
            }
            // Git can list an untracked parent alongside its ignored children.
            // Only a collapsed directory stands for the entire subtree.
            if raw.ends_with(b"/") && ignored.peek().is_some_and(|next| next.starts_with(raw)) {
                continue;
            }
            result.ignored.insert(std::str::from_utf8(raw).ok()?.into());
        }
        let mut budget = MAX_CAPTURE;
        for raw in names.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            let path = std::str::from_utf8(raw).ok()?;
            if path.len() > MAX_PATH {
                return None;
            }
            let hidden =
                |part: &str| !shown(part) || part.to_ascii_lowercase().starts_with(".env.");
            if path.trim_end_matches('/').split('/').any(hidden) {
                continue;
            }
            if path.contains(['\\', ':']) {
                result.files.insert(path.into(), Content::Unavailable);
                continue;
            }
            if path.ends_with('/') {
                result.nested.insert(path.to_owned());
                continue;
            }
            if result.files.contains_key(path) {
                // In particular, never report an unresolved merge as a single file.
                return None;
            }
            // A newly visible path is not a proven creation. Do not even
            // read the contents when its old state was excluded.
            if budget == 0 || before.is_some_and(|old| old.excluded(path)) {
                result.files.insert(path.into(), Content::Unavailable);
                continue;
            }
            let content = match result.observe(&dir, path, &mut budget) {
                Ok(Some(content)) => content,
                Ok(None) => continue,
                // A tracked file can already have been deleted from the checkout.
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(_) => Content::Unavailable,
            };
            result.files.insert(path.to_owned(), content);
        }
        root.open().ok()?;
        (!stop.load(Ordering::Acquire)).then_some(result)
    }

    fn excluded(&self, path: &str) -> bool {
        !self.files.contains_key(path)
            && (self.ignored.contains(path)
                || path.match_indices('/').any(|(i, _)| {
                    let dir = &path[..=i];
                    self.ignored.contains(dir) || self.nested.contains(dir)
                }))
    }

    fn observe(
        &mut self,
        root: &Dir,
        path: &str,
        budget: &mut usize,
    ) -> std::io::Result<Option<Content>> {
        let mut parts = path.split('/');
        let name = parts.next_back().ok_or(ErrorKind::InvalidInput)?;
        let mut parent: Option<Dir> = None;
        let mut prefix = String::new();
        for part in parts {
            let child = parent.as_ref().unwrap_or(root).child(part)?;
            prefix.push_str(part);
            prefix.push('/');
            if child.has_git()? {
                self.nested.insert(prefix);
                return Ok(None);
            }
            parent = Some(child);
        }
        let (bytes, clipped) = parent
            .as_ref()
            .unwrap_or(root)
            .read(name, MAX_BYTES.min(*budget))?;
        *budget -= bytes.len();
        Ok(Some(if clipped {
            Content::Unavailable
        } else if bytes.contains(&0) {
            Content::Binary(Sha256::digest(bytes).into())
        } else {
            match String::from_utf8(bytes) {
                Ok(text) => Content::Text(text),
                Err(e) => Content::Binary(Sha256::digest(e.into_bytes()).into()),
            }
        }))
    }

    fn gone(root: &Dir, path: &str) -> bool {
        let mut parts = path.split('/');
        let Some(name) = parts.next_back() else {
            return false;
        };
        let mut parent: Option<Dir> = None;
        for part in parts {
            match parent.as_ref().unwrap_or(root).child(part) {
                Ok(child) if child.has_git().is_ok_and(|nested| !nested) => parent = Some(child),
                Err(error) if error.kind() == ErrorKind::NotFound => return true,
                _ => return false,
            }
        }
        parent.as_ref().unwrap_or(root).absent(name)
    }

    pub(super) fn compare(
        self,
        after: Self,
        root: &Dir,
        stop: &AtomicBool,
    ) -> Option<(Vec<FileChange>, u32)> {
        let paths: BTreeSet<_> = self.files.keys().chain(after.files.keys()).collect();
        let mut files = Vec::new();
        let mut omitted = 0;
        let mut limits = Limits {
            lines: MAX_LINES,
            cells: 2_000_000,
            bytes: MAX_RESPONSE / 2,
        };
        for path in paths {
            if stop.load(Ordering::Acquire) {
                return None;
            }
            let blocked = path.match_indices('/').any(|(i, _)| {
                let parent = &path[..=i];
                self.nested.contains(parent) || after.nested.contains(parent)
            });
            let old = self.files.get(path);
            let new = after.files.get(path);
            if blocked
                || matches!(old, Some(Content::Unavailable))
                || matches!(new, Some(Content::Unavailable))
                || (new.is_none() && !Self::gone(root, path))
            {
                omitted += 1;
                continue;
            }
            if old == new {
                continue;
            }
            if files.len() == MAX_FILES {
                omitted += 1;
                continue;
            }
            match difference(path, old, new, &mut limits) {
                Some(file) => files.push(file),
                None => omitted += 1,
            }
        }
        Some((files, omitted))
    }
}

struct Limits {
    lines: usize,
    cells: usize,
    bytes: usize,
}

fn difference(
    path: &str,
    old: Option<&Content>,
    new: Option<&Content>,
    limits: &mut Limits,
) -> Option<FileChange> {
    let status = match (old, new) {
        (None, _) => "A",
        (_, None) => "D",
        _ => "M",
    };
    let mut file = FileChange {
        path: path.into(),
        old_path: None,
        status: status.into(),
        add: 0,
        del: 0,
        binary: false,
        lines: vec![],
    };
    fn text(value: Option<&Content>) -> Option<&str> {
        match value {
            None => Some(""),
            Some(Content::Text(t)) => Some(t),
            _ => None,
        }
    }
    let (Some(a), Some(b)) = (text(old), text(new)) else {
        file.binary = true;
        return Some(file);
    };
    let remaining = limits.bytes.checked_sub(a.len() + b.len())?;
    // Keep line endings for equality. A change to the final LF is still a change.
    let rows = |source: &str| source.split_inclusive('\n').take(limits.lines + 1).count();
    if rows(a).max(rows(b)) > limits.lines {
        return None;
    }
    let a: Vec<_> = a.split_inclusive('\n').collect();
    let b: Vec<_> = b.split_inclusive('\n').collect();
    let prefix = a.iter().zip(&b).take_while(|(l, r)| l == r).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(l, r)| l == r)
        .count();
    let (ae, be) = (a.len() - suffix, b.len() - suffix);
    // Exact line LCS for the changed middle. Refuse a quadratic allocation
    // above the shared budget instead of presenting a made-up replacement.
    let width = be - prefix + 1;
    let size = (ae - prefix + 1).checked_mul(width)?;
    limits.cells = limits.cells.checked_sub(size)?;
    let mut lcs = vec![0u16; size];
    let at = |i: usize, j: usize| (i - prefix) * width + (j - prefix);
    for i in (prefix..ae).rev() {
        for j in (prefix..be).rev() {
            lcs[at(i, j)] = if a[i] == b[j] {
                1 + lcs[at(i + 1, j + 1)]
            } else {
                lcs[at(i + 1, j)].max(lcs[at(i, j + 1)])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if file.lines.len() == limits.lines {
            return None;
        }
        let (left, right, kind, line) =
            if i < prefix || (i >= ae && j >= be) || (i < ae && j < be && a[i] == b[j]) {
                i += 1;
                j += 1;
                (Some(i as u32), Some(j as u32), " ", a[i - 1])
            } else if i < ae && (j == be || lcs[at(i + 1, j)] >= lcs[at(i, j + 1)]) {
                i += 1;
                file.del += 1;
                (Some(i as u32), None, "-", a[i - 1])
            } else {
                j += 1;
                file.add += 1;
                (None, Some(j as u32), "+", b[j - 1])
            };
        file.lines.push(DiffLine {
            a: left,
            b: right,
            kind: kind.into(),
            text: line
                .strip_suffix("\r\n")
                .or_else(|| line.strip_suffix('\n'))
                .unwrap_or(line)
                .into(),
        });
    }
    limits.lines -= file.lines.len();
    limits.bytes = remaining;
    Some(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowance() -> Limits {
        Limits {
            lines: MAX_LINES,
            cells: 2_000_000,
            bytes: MAX_RESPONSE / 2,
        }
    }

    fn between(a: &str, b: &str, limits: &mut Limits) -> Option<FileChange> {
        difference(
            "example",
            Some(&Content::Text(a.into())),
            Some(&Content::Text(b.into())),
            limits,
        )
    }

    #[test]
    fn both_sides_are_complete_even_with_repetitions_and_blank_lines() {
        let cases = [
            "",
            "a",
            "a\n",
            "\n\n",
            "a\na\nb\n",
            "\na\na\n",
            "été\n\nx\n",
            "茶\na\nb\n",
        ];
        for a in cases {
            for b in cases {
                let f = between(a, b, &mut allowance()).unwrap();
                let mut left = vec![];
                let mut right = vec![];
                for line in &f.lines {
                    if let Some(n) = line.a {
                        left.push(line.text.as_str());
                        assert_eq!(n as usize, left.len());
                    }
                    if let Some(n) = line.b {
                        right.push(line.text.as_str());
                        assert_eq!(n as usize, right.len());
                    }
                    assert_eq!(
                        (line.a.is_some(), line.b.is_some()),
                        (line.kind != "+", line.kind != "-")
                    );
                }
                assert_eq!(left, a.lines().collect::<Vec<_>>());
                assert_eq!(right, b.lines().collect::<Vec<_>>());
                assert_eq!(
                    f.add as usize,
                    f.lines.iter().filter(|l| l.kind == "+").count()
                );
                assert_eq!(
                    f.del as usize,
                    f.lines.iter().filter(|l| l.kind == "-").count()
                );
                assert_eq!(a == b, f.add == 0 && f.del == 0);
            }
        }
        let win = between("one\r\n", "two\r\n", &mut allowance()).unwrap();
        assert_eq!(win.lines[0].text, "one");
        assert_eq!(win.lines[1].text, "two");
    }

    #[test]
    fn six_thousand_plus_lines_count_even_without_a_trailing_lf() {
        let text = format!("{}fin", "++ligne\n".repeat(5999));
        let f = difference("six", None, Some(&Content::Text(text)), &mut allowance()).unwrap();
        assert_eq!((f.status.as_str(), f.add, f.del), ("A", 6000, 0));
        assert_eq!(f.lines[5999].b, Some(6000));
        assert_eq!(f.lines[5999].text, "fin");
    }

    #[test]
    fn resource_limits_reject_whole_files_without_inventing_a_patch() {
        let mut budget = allowance();
        assert!(between(&"a\n".repeat(1500), &"b\n".repeat(1500), &mut budget).is_none());
        assert!(between("one", "two", &mut budget).is_some());
        assert!(between("", &"a\n".repeat(MAX_LINES + 1), &mut budget).is_none());
        assert!(between("", &"a".repeat(MAX_RESPONSE / 2 + 1), &mut budget).is_none());
        budget.lines = 1;
        assert!(between("one", "two", &mut budget).is_none());
        assert_eq!(budget.lines, 1);
    }
}
