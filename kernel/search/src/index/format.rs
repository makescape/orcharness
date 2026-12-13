//! On-disk index of one commit, the layout Cursor describes: `postings.bin`
//! (delta-varint file ids, list after list), `lookup.bin` (sorted entries
//! `[trigram u32, count u32, offset u64]`, little-endian, mapped in memory),
//! `files.bin` (paths of the commit, NUL-separated, sorted) and `meta.json`.
//! A directory is written once and never modified; opening checks it whole,
//! and decoding is bounds-checked: a damaged index is an error, not a panic.
use super::trigram::Trigram;
use memmap2::Mmap;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

/// Format version written into the index metadata.
pub const VERSION: u32 = 1;
const ENTRY: usize = 16;

/// An index could not be opened or validated.
#[derive(Debug, thiserror::Error)]
pub enum FormatError {
    /// An index file operation failed.
    #[error("index: {0}")]
    Io(#[from] std::io::Error),
    /// The published index data did not satisfy the format's invariants.
    #[error("damaged index: {0}")]
    Corrupt(String),
    /// The stored format version differs from the supported version.
    #[error("index of another version ({0}), to rebuild")]
    Version(u32),
}

fn corrupt(message: impl Into<String>) -> FormatError {
    FormatError::Corrupt(message.into())
}

/// Header data validated before an index is used for search.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Meta {
    /// On-disk index format version.
    pub version: u32,
    /// Full Git commit ID whose regular files the index represents.
    pub commit: String,
    /// Number of regular-file paths in the indexed tree.
    pub files: usize,
    /// Files with postings (text, not too large).
    pub indexed: usize,
    /// Total text bytes read into the index.
    pub text_bytes: u64,
}

/// One posting list being built: delta-varint ids, appended in id order.
#[derive(Default)]
pub struct List {
    bytes: Vec<u8>,
    last: u32,
    count: u32,
}

impl List {
    /// Appends the next ascending file identifier to the compressed posting list.
    pub fn push(&mut self, id: u32) {
        let mut delta = id - self.last;
        while delta >= 0x80 {
            self.bytes.push(delta as u8 | 0x80);
            delta >>= 7;
        }
        self.bytes.push(delta as u8);
        self.last = id;
        self.count += 1;
    }
}

fn create(dir: &Path, name: &str) -> std::io::Result<BufWriter<File>> {
    let file = orcharness_kernel_platform::private_file(
        std::fs::OpenOptions::new().write(true).create_new(true),
    )
    .open(dir.join(name))?;
    Ok(BufWriter::new(file))
}

fn close(mut writer: BufWriter<File>) -> std::io::Result<()> {
    writer.flush()?;
    writer.get_ref().sync_all()
}

/// Writes a complete index into the empty directory `dir`.
pub fn write(
    dir: &Path,
    meta: &Meta,
    files: &[String],
    mut lists: Vec<(Trigram, List)>,
) -> Result<(), FormatError> {
    lists.sort_unstable_by_key(|(t, _)| *t);
    let mut postings = create(dir, "postings.bin")?;
    let mut lookup = create(dir, "lookup.bin")?;
    let mut offset = 0u64;
    for (trigram, list) in &lists {
        postings.write_all(&list.bytes)?;
        lookup.write_all(&trigram.to_le_bytes())?;
        lookup.write_all(&list.count.to_le_bytes())?;
        lookup.write_all(&offset.to_le_bytes())?;
        offset += list.bytes.len() as u64;
    }
    close(postings)?;
    close(lookup)?;
    let mut names = create(dir, "files.bin")?;
    for path in files {
        names.write_all(path.as_bytes())?;
        names.write_all(&[0])?;
    }
    close(names)?;
    let mut meta_file = create(dir, "meta.json")?;
    meta_file.write_all(&serde_json::to_vec(meta).map_err(std::io::Error::other)?)?;
    close(meta_file)?;
    Ok(())
}

/// Read-only index of a Git tree backed by memory-mapped posting files.
pub struct Index {
    /// Version, commit and corpus totals from the validated metadata.
    pub meta: Meta,
    /// Paths of the commit, sorted: file id = position.
    pub files: Vec<String>,
    lookup: Mmap,
    postings: Mmap,
}

fn map(path: &Path) -> std::io::Result<Mmap> {
    let file = File::open(path)?;
    // SAFETY: index files are written once, before the directory is renamed
    // into place, and never modified afterwards (removal keeps the mapping).
    unsafe { Mmap::map(&file) }
}

impl Index {
    /// Opens the published index files and checks their version and structure.
    pub fn open(dir: &Path) -> Result<Self, FormatError> {
        let meta: Meta = serde_json::from_slice(&std::fs::read(dir.join("meta.json"))?)
            .map_err(|e| corrupt(format!("meta.json: {e}")))?;
        if meta.version != VERSION {
            return Err(FormatError::Version(meta.version));
        }
        let names = std::fs::read(dir.join("files.bin"))?;
        let mut files = Vec::with_capacity(meta.files);
        if !names.is_empty() {
            if names.last() != Some(&0) {
                return Err(corrupt("files.bin is not NUL-terminated"));
            }
            for name in names[..names.len() - 1].split(|b| *b == 0) {
                files.push(
                    String::from_utf8(name.to_vec()).map_err(|_| corrupt("files.bin: UTF-8"))?,
                );
            }
        }
        if files.len() != meta.files || !files.windows(2).all(|w| w[0] < w[1]) {
            return Err(corrupt(
                "files.bin does not match meta.json or is not sorted",
            ));
        }
        let index = Self {
            lookup: map(&dir.join("lookup.bin"))?,
            postings: map(&dir.join("postings.bin"))?,
            files,
            meta,
        };
        index.check()?;
        Ok(index)
    }

    fn entries(&self) -> usize {
        self.lookup.len() / ENTRY
    }

    fn entry(&self, i: usize) -> (Trigram, u32, u64) {
        let e = &self.lookup[i * ENTRY..(i + 1) * ENTRY];
        let u32_at = |at: usize| u32::from_le_bytes([e[at], e[at + 1], e[at + 2], e[at + 3]]);
        let offset = u64::from_le_bytes(e[8..16].try_into().expect("8 bytes"));
        (u32_at(0), u32_at(4), offset)
    }

    /// Keys strictly increasing, offsets increasing and inside postings.bin.
    fn check(&self) -> Result<(), FormatError> {
        if !self.lookup.len().is_multiple_of(ENTRY) {
            return Err(corrupt("lookup.bin size"));
        }
        let mut previous: Option<(Trigram, u64)> = None;
        for i in 0..self.entries() {
            let (key, count, offset) = self.entry(i);
            if key >= 1 << 24 || count == 0 || count as usize > self.files.len() {
                return Err(corrupt(format!("lookup entry {i}")));
            }
            if offset > self.postings.len() as u64 {
                return Err(corrupt(format!(
                    "offset of entry {i} past the end of postings.bin"
                )));
            }
            if let Some((k, o)) = previous {
                if key <= k || offset < o {
                    return Err(corrupt(format!("lookup.bin not sorted at entry {i}")));
                }
            }
            previous = Some((key, offset));
        }
        Ok(())
    }

    /// Sorted ids of the files containing `t`.
    pub fn list(&self, t: Trigram) -> Result<Vec<u32>, FormatError> {
        let (mut lo, mut hi) = (0, self.entries());
        while lo < hi {
            let mid = (lo + hi) / 2;
            let (key, count, offset) = self.entry(mid);
            match key.cmp(&t) {
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
                std::cmp::Ordering::Equal => return self.decode(count, offset as usize),
            }
        }
        Ok(Vec::new())
    }

    fn decode(&self, count: u32, mut pos: usize) -> Result<Vec<u32>, FormatError> {
        let mut ids = Vec::with_capacity(count as usize);
        let mut id = 0u32;
        for n in 0..count {
            let (mut value, mut shift) = (0u32, 0);
            loop {
                let byte = *self
                    .postings
                    .get(pos)
                    .ok_or_else(|| corrupt("posting list past the end of postings.bin"))?;
                pos += 1;
                if shift > 28 {
                    return Err(corrupt("varint too long"));
                }
                value |= ((byte & 0x7f) as u32) << shift;
                if byte < 0x80 {
                    break;
                }
                shift += 7;
            }
            if n > 0 && value == 0 {
                return Err(corrupt("duplicate id in a posting list"));
            }
            id = id
                .checked_add(value)
                .filter(|id| (*id as usize) < self.files.len())
                .ok_or_else(|| corrupt("file id out of range"))?;
            ids.push(id);
        }
        Ok(ids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(dir: &Path) {
        let mut a = List::default();
        a.push(0);
        a.push(2);
        let mut b = List::default();
        b.push(1);
        let meta = Meta {
            version: VERSION,
            commit: "c".into(),
            files: 3,
            indexed: 3,
            text_bytes: 9,
        };
        let files = ["a".to_owned(), "b".into(), "c".into()];
        write(dir, &meta, &files, vec![(7, b), (5, a)]).unwrap();
    }

    #[test]
    fn written_lists_read_back() {
        let dir = tempfile::tempdir().unwrap();
        sample(dir.path());
        let index = Index::open(dir.path()).unwrap();
        assert_eq!(index.list(5).unwrap(), [0, 2]);
        assert_eq!(index.list(7).unwrap(), [1]);
        assert_eq!(index.list(6).unwrap(), Vec::<u32>::new());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join("postings.bin"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn damage_is_an_error_never_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        sample(dir.path());
        let lookup = dir.path().join("lookup.bin");
        let original = std::fs::read(&lookup).unwrap();
        // Truncated lookup.
        std::fs::write(&lookup, &original[..20]).unwrap();
        assert!(matches!(
            Index::open(dir.path()),
            Err(FormatError::Corrupt(_))
        ));
        // Keys out of order.
        let mut swapped = original[16..32].to_vec();
        swapped.extend_from_slice(&original[..16]);
        std::fs::write(&lookup, &swapped).unwrap();
        assert!(matches!(
            Index::open(dir.path()),
            Err(FormatError::Corrupt(_))
        ));
        std::fs::write(&lookup, &original).unwrap();
        // Postings that point past the files.
        std::fs::write(dir.path().join("postings.bin"), [0x7f, 0x7f, 0x05]).unwrap();
        let index = Index::open(dir.path()).unwrap();
        assert!(matches!(index.list(5), Err(FormatError::Corrupt(_))));
        assert!(matches!(index.list(7), Err(FormatError::Corrupt(_))));
        // Another version.
        let meta = dir.path().join("meta.json");
        let text = std::fs::read_to_string(&meta)
            .unwrap()
            .replace("\"version\":1", "\"version\":9");
        std::fs::write(&meta, text).unwrap();
        assert!(matches!(
            Index::open(dir.path()),
            Err(FormatError::Version(9))
        ));
    }
}
