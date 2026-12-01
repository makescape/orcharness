//! Experimental `sandbox.linux_absent_guard`, off by default: the protected paths
//! (`write_denied`) absent when a kernel starts. A mount needs a target, so the
//! launcher creates one: an empty regular file at the path, on the real file system,
//! which [`super::ns::protect`] then binds read-only like any protected path. Creating,
//! writing, renaming or linking onto the name fails inside the sandbox; its folder stays
//! writable for every other name. The technique is Codex CLI's (`synthetic_mount_targets`
//! of its bubblewrap launcher), with its costs: the placeholders are real files of the
//! user's worktree while the kernel runs (docs/agents/linux.md lists what was measured).
//!
//! Always a file, never a folder: a protected path is a prefix of the policy
//! (`.env`, `.github`, `Cargo.lock`), whose kind nothing says. A file holds the name for
//! both kinds inside the sandbox (`open` and `mkdir` fail, and nothing can be made beneath
//! it), at the cost that a host tool creating a folder there meanwhile fails too.
//!
//! The registry is a folder of the data directory, out of every kernel's reach: one file
//! per launcher, named after its pid and start time, holding one line per placeholder
//! (`<dev> <inode> <path in hex>`), and a lock file serializing the launchers of the
//! machine. Each launch, under the lock: removes the still-empty placeholders of launchers
//! that are gone (killed, so they could not clean up), then makes its own and writes each
//! one to its record before the next. At its end, under the lock again, it unmounts and
//! removes each placeholder that is still the empty file it made (same device and inode,
//! regular, empty) and that no live launcher's record lists, then removes its record. A
//! placeholder a live launch made and another launch found existing is listed by both,
//! so that the end of one never lifts the other's protection. A file someone filled or
//! replaced is never removed, nor is anything not listed.
//!
//! Everything happens in the launcher, before it enters its namespaces (creation, sweep)
//! and once its init is gone (removal), with descriptors opened beforehand: the data
//! folder and the worktree may be hidden in its mount namespace by then.

use std::collections::HashSet;
use std::ffi::{CString, OsStr, OsString};
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

const LOCK: &str = "lock";

/// A placeholder's identity: what tells the file this launch made from any other.
type Id = (u64, u64);

struct Placeholder {
    path: PathBuf,
    /// Its folder, opened before the namespaces.
    folder: OwnedFd,
    name: CString,
    id: Id,
}

/// The placeholders of one launch. Removed on drop, so that a launch that fails after
/// making them leaves none; the init and the program never drop it (they leave by
/// `exit` or `exec`).
pub(crate) struct Placeholders {
    registry: OwnedFd,
    /// The machine's `/proc`, opened before the namespaces: once the init mounts the
    /// namespace's own, the other launchers' pids are no longer seen through the path.
    proc: OwnedFd,
    /// The mount namespace the launcher started in (its inode): no unmount there.
    started_in: Option<u64>,
    lock: std::fs::File,
    record: CString,
    /// Made by this launch, or made by a live one and found here: removed at the end.
    placeholders: Vec<Placeholder>,
    /// Paths of `Plan::absent` to bind after the protected ones: made here, or found
    /// existing at launch (not links).
    bind: Vec<PathBuf>,
}

impl Placeholders {
    /// Sweeps what launchers that are gone left, then makes a placeholder for each path
    /// of `absent`, and for each path of `protected` the sweep removed; adopts the
    /// placeholders of live launches found in `protected`.
    pub(crate) fn make(
        registry: &Path,
        absent: &[PathBuf],
        protected: &[PathBuf],
    ) -> Result<Self, String> {
        let error = |what: &str, e: std::io::Error| {
            format!(
                "registre des chemins protégés absents {} : {what} : {e}",
                registry.display()
            )
        };
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(registry)
            .map_err(|e| error("dossier", e))?;
        let folder = open_at(None, registry, libc::O_PATH | libc::O_DIRECTORY)
            .map_err(|e| error("dossier", e))?;
        let lock = open_at(
            Some(&folder),
            Path::new(LOCK),
            libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW,
        )
        .map(std::fs::File::from)
        .map_err(|e| error("verrou", e))?;
        let proc = open_at(None, Path::new("/proc"), libc::O_PATH | libc::O_DIRECTORY)
            .map_err(|e| error("/proc", e))?;
        let me = launcher_id(&proc).map_err(|e| error("identité du lanceur", e))?;
        let record = CString::new(me).map_err(|e| error("nom", e.into()))?;
        let started_in = mount_namespace(&proc);
        let mut made = Self {
            registry: folder,
            proc,
            started_in,
            lock,
            record,
            placeholders: Vec::new(),
            bind: Vec::new(),
        };
        made.locked(|made| made.fill(absent, protected))
            .map_err(|e| error("création", e))?;
        Ok(made)
    }

    /// The paths this launch made for `Plan::absent`, to bind after the existing ones.
    pub(crate) fn to_bind(&self) -> &[PathBuf] {
        &self.bind
    }

    /// Descriptors the launcher must keep open until [`Drop`].
    pub(crate) fn fds(&self) -> Vec<RawFd> {
        let mut fds = vec![
            self.registry.as_raw_fd(),
            self.proc.as_raw_fd(),
            self.lock.as_raw_fd(),
        ];
        fds.extend(self.placeholders.iter().map(|p| p.folder.as_raw_fd()));
        fds
    }

    fn locked<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        // SAFETY: plain syscall on an open descriptor; released when the file closes too.
        if unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        let result = run(self);
        // SAFETY: as above.
        unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) };
        result
    }

    fn fill(&mut self, absent: &[PathBuf], protected: &[PathBuf]) -> std::io::Result<()> {
        let live = sweep(&self.registry, &self.proc, &self.record)?;
        let mut candidates: Vec<(&PathBuf, bool)> = Vec::new();
        for path in absent {
            if !candidates.iter().any(|(seen, _)| *seen == path) {
                candidates.push((path, true));
            }
        }
        for path in protected {
            match std::fs::symlink_metadata(path) {
                // Removed by the sweep: made again, bound by the loop of protected paths.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    candidates.push((path, false))
                }
                // A live launch's placeholder: listed here too, so that its end keeps it.
                Ok(meta) if listed(&meta, &live) => self.adopt(path, &meta)?,
                // Anything else is the loop of protected paths' to bind, as with the flag off.
                _ => {}
            }
        }
        for (path, to_bind) in candidates {
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let folder = match open_at(None, parent, libc::O_PATH | libc::O_DIRECTORY) {
                Ok(folder) => folder,
                // Its folder is gone: nothing to create in, the path stays creatable.
                Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
                Err(e) => return Err(e),
            };
            let created = open_at(
                Some(&folder),
                Path::new(name),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW,
            );
            let file = match created {
                Ok(file) => file,
                // Made meanwhile, by the user or another launch: bound as it is, unless it
                // is a link (a link is never bound, as when the flag is off).
                Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                    if to_bind {
                        let meta = std::fs::symlink_metadata(path)?;
                        if !meta.file_type().is_symlink() {
                            if listed(&meta, &live) {
                                self.adopt(path, &meta)?;
                            }
                            self.bind.push(path.clone());
                        }
                    }
                    continue;
                }
                // The sandbox cannot create it either: nothing to hold.
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(libc::EACCES | libc::EPERM | libc::EROFS | libc::ENOTDIR)
                    ) =>
                {
                    continue
                }
                Err(e) => return Err(e),
            };
            let id = identity(&file)?;
            drop(file);
            // Listed before anything else: a launcher killed past this line leaves a
            // placeholder the next launch can tell from anyone else's file.
            let placeholder = Placeholder {
                path: path.clone(),
                folder,
                name: c_name(name)?,
                id,
            };
            self.write_line(&placeholder)?;
            self.placeholders.push(placeholder);
            if to_bind {
                self.bind.push(path.clone());
            }
        }
        Ok(())
    }

    fn adopt(&mut self, path: &Path, meta: &std::fs::Metadata) -> std::io::Result<()> {
        use std::os::unix::fs::MetadataExt;
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Ok(());
        };
        let placeholder = Placeholder {
            path: path.to_path_buf(),
            folder: open_at(None, parent, libc::O_PATH | libc::O_DIRECTORY)?,
            name: c_name(name)?,
            id: (meta.dev(), meta.ino()),
        };
        self.write_line(&placeholder)?;
        self.placeholders.push(placeholder);
        Ok(())
    }

    fn write_line(&self, placeholder: &Placeholder) -> std::io::Result<()> {
        let mut record = std::fs::File::from(open_at(
            Some(&self.registry),
            Path::new(OsStr::from_bytes(self.record.as_bytes())),
            libc::O_WRONLY | libc::O_CREAT | libc::O_APPEND | libc::O_NOFOLLOW,
        )?);
        let (dev, ino) = placeholder.id;
        let line = format!("{dev} {ino} {}\n", hex(placeholder.path.as_os_str()));
        record.write_all(line.as_bytes())?;
        record.sync_data()
    }

    /// Unmounts each placeholder in the launcher's namespace, then removes those still
    /// the empty file listed and listed by no other live launcher, then the record.
    fn remove(&mut self) -> std::io::Result<()> {
        let live = live_others(&self.registry, &self.proc, &self.record)?;
        // A launch that failed before its namespaces: nothing of it is mounted, and the
        // user's mounts are not the launcher's to touch.
        let entered = self.started_in.is_none() || mount_namespace(&self.proc) != self.started_in;
        for placeholder in &self.placeholders {
            if let Ok(target) = CString::new(placeholder.path.as_os_str().as_bytes()) {
                // Not a mount point any more (never bound, or detached when someone
                // removed the file): EINVAL, nothing else is touched.
                if entered {
                    // SAFETY: a valid C string.
                    unsafe { libc::umount2(target.as_ptr(), libc::MNT_DETACH) };
                }
            }
            if live.contains(&placeholder.id) {
                continue;
            }
            if still_empty_and_same(&placeholder.folder, &placeholder.name, placeholder.id) {
                // SAFETY: a valid descriptor and C string.
                unsafe {
                    libc::unlinkat(placeholder.folder.as_raw_fd(), placeholder.name.as_ptr(), 0)
                };
            }
        }
        // SAFETY: as above.
        unsafe { libc::unlinkat(self.registry.as_raw_fd(), self.record.as_ptr(), 0) };
        Ok(())
    }
}

impl Drop for Placeholders {
    fn drop(&mut self) {
        if self.placeholders.is_empty() {
            // Nothing made nor adopted: the record was never written.
            return;
        }
        // Best effort: what is left is removed by the next launch's sweep.
        let _ = self.locked(Self::remove);
    }
}

/// Removes the records of launchers that are gone, and their placeholders still empty
/// and the same; returns the placeholders the live ones list.
fn sweep(registry: &OwnedFd, proc: &OwnedFd, me: &CString) -> std::io::Result<HashSet<Id>> {
    let records = records(registry, proc, me)?;
    let live: HashSet<Id> = records
        .iter()
        .filter(|record| record.alive)
        .flat_map(|record| record.lines.iter().map(|(id, _)| *id))
        .collect();
    for record in records.iter().filter(|record| !record.alive) {
        for (id, path) in &record.lines {
            if live.contains(id) {
                continue;
            }
            let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
                continue;
            };
            let Ok(folder) = open_at(None, parent, libc::O_PATH | libc::O_DIRECTORY) else {
                continue;
            };
            let Ok(name) = c_name(name) else { continue };
            if still_empty_and_same(&folder, &name, *id) {
                // SAFETY: a valid descriptor and C string.
                unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), 0) };
            }
        }
        // SAFETY: as above.
        unsafe { libc::unlinkat(registry.as_raw_fd(), record.name.as_ptr(), 0) };
    }
    Ok(live)
}

/// What the other live launchers list, for the end of a launch.
fn live_others(registry: &OwnedFd, proc: &OwnedFd, me: &CString) -> std::io::Result<HashSet<Id>> {
    Ok(records(registry, proc, me)?
        .iter()
        .filter(|record| record.alive)
        .flat_map(|record| record.lines.iter().map(|(id, _)| *id))
        .collect())
}

struct Record {
    name: CString,
    alive: bool,
    lines: Vec<(Id, PathBuf)>,
}

/// Every record of the registry but `me`. A line that does not read is skipped: the
/// registry is the launchers' alone, so it can only be a write cut short.
fn records(registry: &OwnedFd, proc: &OwnedFd, me: &CString) -> std::io::Result<Vec<Record>> {
    let mut records = Vec::new();
    for name in names(registry)? {
        let Some(text) = name.to_str() else { continue };
        if text == LOCK || text.as_bytes() == me.as_bytes() {
            continue;
        }
        let Some((pid, start)) = text.split_once('-') else {
            continue;
        };
        let (Ok(pid), Ok(start)) = (pid.parse::<i32>(), start.parse::<u64>()) else {
            continue;
        };
        let name = c_name(&name)?;
        let file = match open_at(
            Some(registry),
            Path::new(OsStr::from_bytes(name.as_bytes())),
            libc::O_RDONLY | libc::O_NOFOLLOW,
        ) {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => continue,
            Err(e) => return Err(e),
        };
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::fs::File::from(file), &mut text)?;
        let lines = text.lines().filter_map(parse_line).collect();
        records.push(Record {
            name,
            alive: start_time(proc, pid).is_some_and(|now| now == start),
            lines,
        });
    }
    Ok(records)
}

fn parse_line(line: &str) -> Option<(Id, PathBuf)> {
    let mut words = line.split(' ');
    let dev = words.next()?.parse().ok()?;
    let ino = words.next()?.parse().ok()?;
    let path = unhex(words.next()?)?;
    words.next().is_none().then_some(((dev, ino), path))
}

fn listed(meta: &std::fs::Metadata, live: &HashSet<Id>) -> bool {
    use std::os::unix::fs::MetadataExt;
    meta.file_type().is_file() && live.contains(&(meta.dev(), meta.ino()))
}

/// `name` in `folder`, not followed, is still a regular, empty file of identity `id`.
fn still_empty_and_same(folder: &OwnedFd, name: &CString, id: Id) -> bool {
    // SAFETY: fstatat fills the zeroed struct it is given.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let found = unsafe {
        libc::fstatat(
            folder.as_raw_fd(),
            name.as_ptr(),
            &mut stat,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    found == 0
        && stat.st_mode & libc::S_IFMT == libc::S_IFREG
        && stat.st_size == 0
        && (stat.st_dev as u64, stat.st_ino as u64) == id
}

fn identity(fd: &OwnedFd) -> std::io::Result<Id> {
    // SAFETY: fstat fills the zeroed struct it is given.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok((stat.st_dev as u64, stat.st_ino as u64))
}

/// The entries of the folder `dir` names, read through a descriptor of its own: no
/// path, which the launcher's namespace may hide.
fn names(dir: &OwnedFd) -> std::io::Result<Vec<OsString>> {
    let listed = open_at(
        Some(dir),
        Path::new("."),
        libc::O_RDONLY | libc::O_DIRECTORY,
    )?;
    // SAFETY: fdopendir takes the descriptor over; closedir below closes it.
    let stream = unsafe { libc::fdopendir(listed.as_raw_fd()) };
    if stream.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    std::mem::forget(listed);
    let mut names = Vec::new();
    loop {
        // SAFETY: a valid stream; the entry lives until the next call.
        let entry = unsafe { libc::readdir(stream) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(OsStr::from_bytes(name.to_bytes()).to_owned());
        }
    }
    // SAFETY: the stream opened above.
    unsafe { libc::closedir(stream) };
    Ok(names)
}

/// The inode of this process's mount namespace, read through the machine's `/proc`.
fn mount_namespace(proc: &OwnedFd) -> Option<u64> {
    // SAFETY: plain syscall.
    let pid = unsafe { libc::getpid() };
    let name = CString::new(format!("{pid}/ns/mnt")).ok()?;
    // SAFETY: fstatat fills the zeroed struct it is given.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    let found = unsafe { libc::fstatat(proc.as_raw_fd(), name.as_ptr(), &mut stat, 0) };
    (found == 0).then_some(stat.st_ino as u64)
}

/// `<pid>-<start time>` of this launcher: a pid alone may name another process later.
fn launcher_id(proc: &OwnedFd) -> std::io::Result<String> {
    // SAFETY: plain syscall.
    let pid = unsafe { libc::getpid() };
    let start = start_time(proc, pid).ok_or_else(|| std::io::Error::other("/proc/self/stat"))?;
    Ok(format!("{pid}-{start}"))
}

/// Field 22 of `/proc/<pid>/stat`, read after the last `)` (a command may hold one).
fn start_time(proc: &OwnedFd, pid: i32) -> Option<u64> {
    let stat = open_at(
        Some(proc),
        Path::new(&format!("{pid}/stat")),
        libc::O_RDONLY,
    )
    .ok()?;
    let mut text = String::new();
    std::io::Read::read_to_string(&mut std::fs::File::from(stat), &mut text).ok()?;
    let (_, after) = text.rsplit_once(')')?;
    after.split_whitespace().nth(19)?.parse().ok()
}

fn hex(text: &OsStr) -> String {
    text.as_bytes().iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Option<PathBuf> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

fn c_name(name: &OsStr) -> std::io::Result<CString> {
    Ok(CString::new(name.as_bytes())?)
}

/// `name` opened with `flags`, never through a link at its last component, relative to
/// `dir` when given; created `0666` minus the umask, as any new file.
fn open_at(dir: Option<&OwnedFd>, name: &Path, flags: libc::c_int) -> std::io::Result<OwnedFd> {
    let name = CString::new(name.as_os_str().as_bytes())?;
    let dir = dir.map_or(libc::AT_FDCWD, |dir| dir.as_raw_fd());
    let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW;
    // SAFETY: a valid C string and directory descriptor; the result is owned below.
    let fd = unsafe { libc::openat(dir, name.as_ptr(), flags, 0o666 as libc::c_uint) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor just opened and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_survives_its_own_writing() {
        let path = PathBuf::from(OsString::from_vec(b"/w/a b/\xff.env".to_vec()));
        let line = format!("7 42 {}", hex(path.as_os_str()));
        assert_eq!(parse_line(&line), Some(((7, 42), path)));
        for bad in ["", "7 42", "x 42 2f", "7 42 2", "7 42 2f extra"] {
            assert_eq!(parse_line(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_start_time_is_read_after_the_command() {
        let proc = open_at(None, Path::new("/proc"), libc::O_PATH | libc::O_DIRECTORY).unwrap();
        // SAFETY: plain syscall.
        let pid = unsafe { libc::getpid() };
        assert!(start_time(&proc, pid).is_some());
        assert!(start_time(&proc, -1).is_none());
        assert!(launcher_id(&proc).unwrap().starts_with(&format!("{pid}-")));
    }

    #[test]
    fn a_folder_is_listed_through_its_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a"), "").unwrap();
        let fd = open_at(None, dir.path(), libc::O_PATH | libc::O_DIRECTORY).unwrap();
        assert_eq!(names(&fd).unwrap(), vec![OsString::from("a")]);
    }
}
