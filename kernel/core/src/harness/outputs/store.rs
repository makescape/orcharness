//! Where full copies of cut outputs are kept for a task: numbered files under one private
//! folder, opened without following links, 64 MiB per task at most.
use super::{status, KEEP_FROM};
use serde_json::{json, Value};
use std::ffi::{CStr, CString};
use std::fs::{File, Metadata};
use std::io::{self, Write};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};

const TASK_LIMIT: u64 = 64 * 1024 * 1024;
const DIR_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;

pub(in crate::harness) struct OutputStore {
    path: PathBuf,
    dir: File,
}

impl OutputStore {
    pub(in crate::harness) fn open(data: &Path, task: &str, worktree: &Path) -> Option<Self> {
        let parent = data.canonicalize().ok()?.join("scratch").join(task);
        let path = parent.join("outputs");
        let worktree = worktree.canonicalize().ok()?;
        if path.to_str().is_none() || path.starts_with(&worktree) || worktree.starts_with(&path) {
            return None;
        }
        let parent = open_absolute(&parent).ok()?;
        // SAFETY: the parent is pinned and the name holds one component.
        if unsafe { libc::mkdirat(parent.as_raw_fd(), c"outputs".as_ptr(), 0o700) } < 0
            && io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists
        {
            return None;
        }
        let dir = open_at(&parent, c"outputs", DIR_FLAGS, 0).ok()?;
        let store = Self { path, dir };
        store.accessible_path()?;
        Some(store)
    }

    pub(in crate::harness) fn accessible_path(&self) -> Option<&Path> {
        let expected = self.dir.metadata().ok()?;
        let actual = open_absolute(&self.path).ok()?.metadata().ok()?;
        (expected.dev() == actual.dev() && expected.ino() == actual.ino()).then_some(&self.path)
    }

    pub(super) fn publish(&self, text: &str, modifiable: bool) -> Value {
        let mut removed = 0;
        match self.write(text, TASK_LIMIT, &mut removed) {
            Ok(path) => json!({
                "status": "kept",
                "path": path,
                "bytes": text.len(),
                "removed": removed,
                "modifiable": modifiable,
            }),
            Err(_) => status("failed", text.len(), removed),
        }
    }

    fn write(&self, text: &str, quota: u64, removed: &mut usize) -> io::Result<PathBuf> {
        self.accessible_path().ok_or_else(unsafe_path)?;
        let bytes = text.len() as u64;
        if bytes > quota {
            return Err(io::Error::other("retained output exceeds its quota"));
        }
        let mut entries = self.entries()?;
        entries.sort_unstable_by_key(|(number, _, _)| *number);
        let number = entries
            .last()
            .map_or(0, |(number, _, _)| *number)
            .checked_add(1)
            .ok_or_else(|| io::Error::other("retained output number exhausted"))?;
        let name = CString::new(format!("{number}.txt")).expect("number is ASCII");
        let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW;
        let mut file = open_at(&self.dir, &name, flags, 0o600)?;
        let metadata = file.metadata()?;
        let written = (|| {
            let mut total = entries
                .iter()
                .try_fold(bytes, |total, (_, _, info)| {
                    total.checked_add(info.st_size as u64)
                })
                .ok_or_else(|| io::Error::other("retained output size exceeds its quota"))?;
            for (_, entry, before) in entries {
                if total <= quota {
                    break;
                }
                let current = stat_at(&self.dir, &entry)?;
                if !regular(&current)
                    || current.st_dev != before.st_dev
                    || current.st_ino != before.st_ino
                {
                    return Err(unsafe_path());
                }
                unlink_at(&self.dir, &entry)?;
                total -= before.st_size as u64;
                *removed += 1;
            }
            self.accessible_path().ok_or_else(unsafe_path)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            let current = stat_at(&self.dir, &name)?;
            if !matches_file(&current, &metadata) || current.st_size as u64 != bytes {
                return Err(unsafe_path());
            }
            let path = self.accessible_path().ok_or_else(unsafe_path)?;
            Ok(path.join(name.to_str().expect("number is ASCII")))
        })();
        if written.is_err()
            && stat_at(&self.dir, &name).is_ok_and(|info| matches_file(&info, &metadata))
        {
            let _ = unlink_at(&self.dir, &name);
        }
        written
    }

    fn entries(&self) -> io::Result<Vec<(u64, CString, libc::stat)>> {
        // Use a fresh descriptor because dup would share the directory position.
        let listing = open_at(&self.dir, c".", DIR_FLAGS, 0)?;
        // SAFETY: on success the iterator owns this descriptor until closedir.
        let raw = unsafe { libc::fdopendir(listing.as_raw_fd()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let _ = listing.into_raw_fd();
        let stream = DirectoryStream(raw);
        let mut entries = Vec::new();
        // The smallest retained file exceeds KEEP_FROM. A directory with many
        // foreign entries is refused so a cell cannot force an unbounded scan.
        for _ in 0..=TASK_LIMIT as usize / KEEP_FROM + 2 {
            super::super::fs::clear_errno();
            // SAFETY: the live directory stream is exclusive to this call.
            let entry = unsafe { libc::readdir(stream.0) };
            if entry.is_null() {
                let error = io::Error::last_os_error();
                return match error.raw_os_error() {
                    Some(0) | None => Ok(entries),
                    _ => Err(error),
                };
            }
            // SAFETY: readdir returned a valid NUL-terminated name until the next call.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            let Some(number) = entry_number(name) else {
                continue;
            };
            let info = stat_at(&self.dir, name)?;
            if !regular(&info) {
                return Err(unsafe_path());
            }
            entries.push((number, name.to_owned(), info));
        }
        Err(io::Error::other(
            "retained output directory contains too many entries",
        ))
    }
}

struct DirectoryStream(*mut libc::DIR);

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: only this object owns the directory stream.
        unsafe { libc::closedir(self.0) };
    }
}

fn entry_number(name: &CStr) -> Option<u64> {
    let stem = name.to_str().ok()?.strip_suffix(".txt")?;
    let number: u64 = stem.parse().ok()?;
    (number > 0 && stem == number.to_string()).then_some(number)
}

fn regular(info: &libc::stat) -> bool {
    info.st_mode & libc::S_IFMT == libc::S_IFREG && info.st_nlink == 1 && info.st_size >= 0
}

// The native stat field types vary across Unix platforms.
#[allow(clippy::unnecessary_cast)]
fn matches_file(info: &libc::stat, metadata: &Metadata) -> bool {
    regular(info) && info.st_dev as u64 == metadata.dev() && info.st_ino as u64 == metadata.ino()
}

fn unsafe_path() -> io::Error {
    io::Error::other("retained output path changed")
}

fn open_absolute(path: &Path) -> io::Result<File> {
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(unsafe_path());
    }
    let mut dir = File::open("/")?;
    for part in parts {
        let Component::Normal(name) = part else {
            return Err(unsafe_path());
        };
        let name = CString::new(name.as_bytes()).map_err(io::Error::other)?;
        dir = open_at(&dir, &name, DIR_FLAGS, 0)?;
    }
    Ok(dir)
}

fn open_at(dir: &File, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
    // SAFETY: dir is open and name is NUL-terminated.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the opened descriptor is valid and uniquely owned.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn stat_at(dir: &File, name: &CStr) -> io::Result<libc::stat> {
    let mut info = MaybeUninit::uninit();
    // SAFETY: dir is open, name is NUL-terminated and stat storage is writable.
    if unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            name.as_ptr(),
            info.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized the stat.
    Ok(unsafe { info.assume_init() })
}

fn unlink_at(dir: &File, name: &CStr) -> io::Result<()> {
    // SAFETY: dir is open and name is a single NUL-terminated entry, never followed.
    if unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    fn store(dir: &Path) -> OutputStore {
        let worktree = dir.join("worktree");
        fs::create_dir(&worktree).unwrap();
        fs::create_dir_all(dir.join("scratch/task")).unwrap();
        OutputStore::open(dir, "task", &worktree).unwrap()
    }

    #[test]
    fn retained_outputs_evict_oldest_within_quota() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let quota = 10;
        let mut removed = 0;
        let first = store.write("abcd", quota, &mut removed).unwrap();
        let second = store.write("efg", quota, &mut removed).unwrap();
        assert_eq!(removed, 0);
        assert!(store
            .write("way over the quota", quota, &mut removed)
            .is_err());
        assert!(first.exists());
        let third = store.write("hijk", quota, &mut removed).unwrap();
        assert_eq!(removed, 1);
        assert!(!first.exists());
        assert_eq!(fs::read_to_string(second).unwrap(), "efg");
        assert_eq!(fs::read_to_string(third).unwrap(), "hijk");
    }

    #[test]
    fn replaced_retained_output_directory_has_no_published_path() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let worktree = dir.path().join("worktree");
        let moved = worktree.join("moved");
        fs::rename(&store.path, &moved).unwrap();
        symlink(&worktree, &store.path).unwrap();
        let result = store.publish("inspected output", true);
        assert_eq!(result, json!({"status":"failed","bytes":16,"removed":0}));
        assert_eq!(fs::read_dir(&moved).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&worktree).unwrap().count(), 1);
        assert!(OutputStore::open(dir.path(), "task", &worktree).is_none());
    }

    #[test]
    fn retained_output_refuses_link_entries_without_touching_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        let outside = dir.path().join("outside");
        fs::write(&outside, "unchanged").unwrap();
        let entry = store.path.join("1.txt");
        symlink(&outside, &entry).unwrap();
        assert_eq!(store.publish("inspected output", true)["status"], "failed");
        assert_eq!(fs::read_link(&entry).unwrap(), outside);
        fs::remove_file(&entry).unwrap();
        fs::hard_link(&outside, &entry).unwrap();
        assert_eq!(store.publish("inspected output", true)["status"], "failed");
        assert_eq!(fs::read_to_string(outside).unwrap(), "unchanged");
        assert_eq!(fs::read_dir(store.path).unwrap().count(), 1);
    }
}
