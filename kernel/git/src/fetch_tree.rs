//! The files of a public repository read as data (`orcharness-kernel-core`'s
//! `harness/extensions`): one commit fetched into a bare repository of our own, its tree
//! listed, its blobs printed. Nothing is ever checked out, so no filter, hook, attribute or
//! link of that repository acts, and no submodule is entered.
//!
//! The address is the user's, what answers is anybody's: only `https` and `ssh` leave, nothing
//! asks for a password, and the time, the disk and the bytes read are bounded.

use crate::command::bare;
use crate::publish::{bounded, git_message, redact_credentials, Bounds, Cut};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

/// The only transports a fetch may use, whatever `url.<base>.insteadOf` turns the address into.
const PROTOCOLS: &str = "https:ssh";
/// Longest address and reference taken from the user.
const ADDRESS_LIMIT: usize = 2048;
const REFERENCE_LIMIT: usize = 255;
/// A listing longer than this holds far more files than anyone reads.
const LISTING_BYTES: u64 = 16 * 1024 * 1024;
/// What stands for a file kept by Git LFS starts so, and is never longer.
const LFS_POINTER: &[u8] = b"version https://git-lfs.github.com/spec/";
const LFS_POINTER_BYTES: usize = 1024;

/// How much of a repository is read before it is given up.
#[derive(Debug, Clone, Copy)]
pub struct FetchLimits {
    /// For the whole exchange, from the first command to the last blob.
    pub time: Duration,
    /// What the fetched repository may take on disk.
    pub disk: u64,
    /// Files of the folder read.
    pub files: usize,
    /// Bytes of one of them.
    pub file: u64,
    /// Bytes of all of them.
    pub bytes: u64,
}

/// Why a repository was not read.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FetchError {
    /// The address, the reference or the folder cannot be asked for.
    #[error("{0}")]
    Invalid(String),
    /// What it holds is refused; the file is named.
    #[error("{0}")]
    Refused(String),
    /// It did not answer, or not as a repository.
    #[error("{0}")]
    Unreachable(String),
    /// This machine failed: git is missing, the disk is full.
    #[error("{0}")]
    Failed(String),
}

/// One file of the commit, its content not read yet.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Blob {
    path: String,
    executable: bool,
    id: String,
    size: u64,
}

/// One file read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedFile {
    /// Relative to the folder read, with `/`.
    pub path: String,
    /// Whether the commit marks it executable.
    pub executable: bool,
    /// Its bytes in the repository: no line ending is converted.
    pub bytes: Vec<u8>,
}

/// A commit fetched into a bare repository, which goes with [`Fetched::remove`].
pub struct Fetched {
    dir: PathBuf,
    /// The commit read.
    pub commit: String,
    limits: FetchLimits,
    deadline: Instant,
}

/// The bytes of a file kept by Git LFS: a pointer, never the file itself.
pub fn lfs_pointer(bytes: &[u8]) -> bool {
    bytes.len() <= LFS_POINTER_BYTES && bytes.starts_with(LFS_POINTER)
}

/// Whether `url` may be asked: `https://`, `ssh://` or `git@host:path`, on one line, with no
/// password, token, query or fragment in it.
pub fn check_address(url: &str) -> Result<(), FetchError> {
    let invalid = |why: &str| Err(FetchError::Invalid(why.into()));
    if url.is_empty() || url.len() > ADDRESS_LIMIT || !url.is_ascii() {
        return invalid("the address of a Git repository is expected");
    }
    if url.chars().any(|c| c.is_ascii_control() || c == ' ') || url.contains(['?', '#', '\\']) {
        return invalid("the address holds a character it cannot have");
    }
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (Some(scheme.to_ascii_lowercase()), rest),
        None => (None, url),
    };
    let authority = match &scheme {
        Some(_) => rest.split('/').next().unwrap_or_default(),
        // `git@host:path`: what is before the first `:` never holds a `/`.
        None => match rest.split_once(':') {
            Some((before, path)) if !before.contains('/') && !path.is_empty() => before,
            _ => {
                return invalid(
                    "only https://, ssh:// and git@host:path addresses are read; for a folder of this machine, give its absolute path",
                )
            }
        },
    };
    let (user, host) = match authority.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, authority),
    };
    match scheme.as_deref() {
        Some("https") if user.is_some() => {
            return invalid("no user name, password or token in the address: git uses the ones this machine already keeps")
        }
        Some("https" | "ssh") => {}
        None if user.is_none() => return invalid("an ssh address starts with a user: git@host:path"),
        None => {}
        Some(_) => return invalid("only https:// and ssh:// addresses are read"),
    }
    if user.is_some_and(|user| user.is_empty() || user.contains(':') || user.starts_with('-')) {
        return invalid("no password in the address: ssh uses the keys this machine already has");
    }
    let name = host.split(':').next().unwrap_or_default();
    if host.starts_with('-') || (name.is_empty() && !host.starts_with('[')) {
        return invalid("the address names no host");
    }
    Ok(())
}

/// A branch, a tag or a commit, and nothing git would read as something else.
fn check_reference(reference: &str) -> Result<(), FetchError> {
    let odd = |c: char| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, ':' | '+' | '^' | '~' | '*' | '?' | '[' | '\\')
    };
    if reference.is_empty()
        || reference.len() > REFERENCE_LIMIT
        || reference.starts_with('-')
        || reference.contains("..")
        || reference.contains("@{")
        || reference.contains(odd)
    {
        return Err(FetchError::Invalid(
            "a branch, a tag or a commit is expected".into(),
        ));
    }
    Ok(())
}

/// `a/b`, within the repository.
fn check_folder(folder: &str) -> Result<(), FetchError> {
    let fine = |part: &str| {
        !matches!(part, "" | "." | "..")
            && !part.contains(['\\', ':'])
            && !part.chars().any(char::is_control)
    };
    match folder.is_empty() || folder.split('/').all(fine) {
        true => Ok(()),
        false => Err(FetchError::Invalid(
            "the folder is a path within the repository, such as plugins/review".into(),
        )),
    }
}

/// Bytes of the files beneath `dir`, links not followed.
fn size_of(dir: &Path) -> u64 {
    let mut total = 0;
    let mut left = vec![dir.to_path_buf()];
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            match entry.metadata() {
                Ok(meta) if meta.is_dir() => left.push(entry.path()),
                Ok(meta) => total += meta.len(),
                Err(_) => {}
            }
        }
    }
    total
}

fn amount(bytes: u64) -> String {
    match bytes >> 20 {
        0 => format!("{} KiB", bytes >> 10),
        mebibytes => format!("{mebibytes} MiB"),
    }
}

/// Fetches the commit `reference` names (the default branch without one) of `url` into
/// `dir`, which must not exist and is removed when this fails.
pub fn fetch(
    url: &str,
    reference: Option<&str>,
    dir: &Path,
    limits: FetchLimits,
) -> Result<Fetched, FetchError> {
    fetch_over(url, reference, dir, limits, PROTOCOLS, &mut |_| {})
}

fn fetch_over(
    url: &str,
    reference: Option<&str>,
    dir: &Path,
    limits: FetchLimits,
    protocols: &str,
    adjust: &mut dyn FnMut(&mut Command),
) -> Result<Fetched, FetchError> {
    if protocols == PROTOCOLS {
        check_address(url)?;
    }
    reference.map(check_reference).transpose()?;
    let mut fetched = Fetched {
        dir: dir.to_path_buf(),
        commit: String::new(),
        limits,
        deadline: Instant::now() + limits.time,
    };
    match fetched.fetch(url, reference, protocols, adjust) {
        Ok(commit) => {
            fetched.commit = commit;
            Ok(fetched)
        }
        Err(error) => {
            let _ = fetched.remove();
            Err(error)
        }
    }
}

impl Fetched {
    /// A git command in that repository, which it names itself: `safe.bareRepository` may
    /// forbid git to find one.
    fn git(&self) -> Command {
        let mut command = bare(&self.dir, None);
        command.arg("--git-dir=.");
        command
    }

    fn run(
        &self,
        command: Command,
        input: Option<Vec<u8>>,
        output: u64,
        keep: &mut dyn FnMut() -> bool,
    ) -> Result<Output, Cut> {
        bounded(
            command,
            Bounds {
                timeout: self.deadline.saturating_duration_since(Instant::now()),
                output,
                input,
                keep,
            },
        )
    }

    fn late(&self) -> FetchError {
        FetchError::Unreachable(format!(
            "the repository was not read in {} s: try again",
            self.limits.time.as_secs()
        ))
    }

    fn cut(&self, cut: Cut, output: &str) -> FetchError {
        match cut {
            Cut::Spawn(error) => FetchError::Failed(format!("git cannot be started: {error}")),
            Cut::Timeout => self.late(),
            Cut::Stopped => FetchError::Refused(format!(
                "the repository takes more than {}",
                amount(self.limits.disk)
            )),
            Cut::Output => FetchError::Refused(output.into()),
        }
    }

    /// The output of a command that reads this repository alone.
    fn local(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        output: u64,
        over: &str,
    ) -> Result<Vec<u8>, FetchError> {
        let mut command = self.git();
        command.args(args);
        let done = self
            .run(command, input, output, &mut || true)
            .map_err(|cut| self.cut(cut, over))?;
        match done.status.success() {
            true => Ok(done.stdout),
            false => Err(FetchError::Failed(format!(
                "git {}: {}",
                args[0],
                git_message(&done)
            ))),
        }
    }

    fn fetch(
        &self,
        url: &str,
        reference: Option<&str>,
        protocols: &str,
        adjust: &mut dyn FnMut(&mut Command),
    ) -> Result<String, FetchError> {
        std::fs::create_dir(&self.dir).map_err(|error| FetchError::Failed(error.to_string()))?;
        // No template: the user's may hold hooks and settings.
        self.local(
            &["init", "--quiet", "--bare", "--template="],
            None,
            u64::MAX,
            "",
        )?;
        let mut command = self.git();
        command
            // The machine's own settings hold its credential helper. What they rename the
            // address into still leaves by one of these transports, or not at all.
            .env_remove("GIT_CONFIG_NOSYSTEM")
            .env("GIT_ALLOW_PROTOCOL", protocols)
            .args(["-c", "fetch.recurseSubmodules=false"])
            .args(["-c", "fetch.writeCommitGraph=false"])
            .args(["-c", "transfer.bundleURI=false"])
            .args(["-c", "credential.interactive=never"])
            .args([
                "fetch",
                "--quiet",
                "--depth=1",
                "--no-tags",
                "--no-recurse-submodules",
            ])
            .args(["--no-write-commit-graph", "--no-auto-maintenance"])
            .args(["--end-of-options", url, reference.unwrap_or("HEAD")]);
        adjust(&mut command);
        let mut looked = Instant::now();
        let small = &mut || {
            // Files are walked: four times a second is enough to stop a large one.
            if looked.elapsed() < Duration::from_millis(250) {
                return true;
            }
            looked = Instant::now();
            size_of(&self.dir) <= self.limits.disk
        };
        let done = self
            .run(command, None, u64::MAX, small)
            .map_err(|cut| self.cut(cut, ""))?;
        if !done.status.success() {
            return Err(unreached(&git_message(&done), reference));
        }
        // Fetched between two looks.
        if size_of(&self.dir) > self.limits.disk {
            return Err(self.cut(Cut::Stopped, ""));
        }
        let commit = self.local(
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                "FETCH_HEAD^{commit}",
            ],
            None,
            u64::MAX,
            "",
        )?;
        Ok(String::from_utf8_lossy(&commit).trim().to_owned())
    }

    /// The files of `folder` (`""` for the root). Any link, submodule or file of Git LFS there,
    /// and anything past the limits, refuses the whole: nothing is read before the listing is
    /// checked.
    pub fn files(&self, folder: &str) -> Result<Vec<FetchedFile>, FetchError> {
        let blobs = self.listed(folder)?;
        let bytes: u64 = blobs.iter().map(|blob| blob.size).sum();
        let mut asked = Vec::new();
        for blob in &blobs {
            asked.extend_from_slice(blob.id.as_bytes());
            asked.push(b'\n');
        }
        if blobs.is_empty() {
            return Ok(Vec::new());
        }
        // Each answer has a line of its own before it.
        let room = bytes + 256 * blobs.len() as u64;
        let printed = self.local(
            &["cat-file", "--batch"],
            Some(asked),
            room,
            "git printed more than it listed",
        )?;
        let mut rest = printed.as_slice();
        let mut files = Vec::with_capacity(blobs.len());
        for blob in blobs {
            let content = answered(&mut rest, &blob).ok_or_else(|| {
                FetchError::Failed(format!("{}: git did not give this file", blob.path))
            })?;
            if lfs_pointer(content) {
                return Err(FetchError::Refused(format!(
                    "{}: a file kept by Git LFS, which is not read",
                    blob.path
                )));
            }
            files.push(FetchedFile {
                path: blob.path,
                executable: blob.executable,
                bytes: content.to_vec(),
            });
        }
        Ok(files)
    }

    /// The text of the file `path`, for a message about a folder that cannot be read whole;
    /// `None` when it is not there or is too long.
    pub fn text(&self, path: &str) -> Option<String> {
        check_folder(path).ok()?;
        let spec = format!("{}:{path}", self.commit);
        let args = ["cat-file", "blob", "--end-of-options", spec.as_str()];
        let bytes = self.local(&args, None, self.limits.file, "").ok()?;
        String::from_utf8(bytes).ok()
    }

    fn listed(&self, folder: &str) -> Result<Vec<Blob>, FetchError> {
        check_folder(folder)?;
        let tree = match folder {
            "" => self.commit.clone(),
            folder => format!("{}:{folder}", self.commit),
        };
        let kind = self.local(
            &["cat-file", "-t", "--end-of-options", &tree],
            None,
            u64::MAX,
            "",
        );
        let named = kind.is_ok_and(|kind| folder.is_empty() || kind.starts_with(b"tree"));
        if !named {
            return Err(FetchError::Invalid(format!(
                "the repository has no folder {folder}"
            )));
        }
        let listing = self.local(
            &[
                "ls-tree",
                "-r",
                "-z",
                "-l",
                "--full-tree",
                "--end-of-options",
                &tree,
            ],
            None,
            LISTING_BYTES,
            &format!("more than {} files", self.limits.files),
        )?;
        let mut blobs = Vec::new();
        let mut bytes = 0u64;
        for record in listing
            .split(|b| *b == 0)
            .filter(|record| !record.is_empty())
        {
            let blob = self.checked(record)?;
            bytes = bytes.saturating_add(blob.size);
            if blobs.len() == self.limits.files {
                return Err(FetchError::Refused(format!(
                    "{}: more than {} files",
                    blob.path, self.limits.files
                )));
            }
            if bytes > self.limits.bytes {
                return Err(FetchError::Refused(format!(
                    "{}: more than {} in all",
                    blob.path,
                    amount(self.limits.bytes)
                )));
            }
            blobs.push(blob);
        }
        Ok(blobs)
    }

    /// `mode SP type SP id SP size TAB path`.
    fn checked(&self, record: &[u8]) -> Result<Blob, FetchError> {
        let unread = || FetchError::Failed("git printed a listing that cannot be read".into());
        let tab = record.iter().position(|b| *b == b'\t').ok_or_else(unread)?;
        let head = std::str::from_utf8(&record[..tab]).map_err(|_| unread())?;
        let path = std::str::from_utf8(&record[tab + 1..]).map_err(|_| {
            let name = String::from_utf8_lossy(&record[tab + 1..]).into_owned();
            FetchError::Refused(format!("{name}: a file name that is not UTF-8"))
        })?;
        let mut words = head.split_ascii_whitespace();
        let (Some(mode), Some(_), Some(id), Some(size)) =
            (words.next(), words.next(), words.next(), words.next())
        else {
            return Err(unread());
        };
        let refused = |why: String| Err(FetchError::Refused(format!("{path}: {why}")));
        match mode {
            "120000" => return refused("a link, which is not followed".into()),
            "160000" => return refused("a submodule, which is not fetched".into()),
            _ => {}
        }
        let size: u64 = size.parse().map_err(|_| unread())?;
        if size > self.limits.file {
            return refused(format!("more than {}", amount(self.limits.file)));
        }
        Ok(Blob {
            path: path.to_owned(),
            executable: mode == "100755",
            id: id.to_owned(),
            size,
        })
    }

    /// Removes the repository; its files are read-only, its folders are not.
    pub fn remove(&self) -> std::io::Result<()> {
        match std::fs::remove_dir_all(&self.dir) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// The content `cat-file --batch` gives for `blob` at the start of `rest`, moved past it.
fn answered<'a>(rest: &mut &'a [u8], blob: &Blob) -> Option<&'a [u8]> {
    let line = rest.iter().position(|b| *b == b'\n')?;
    let head = std::str::from_utf8(&rest[..line]).ok()?;
    if head != format!("{} blob {}", blob.id, blob.size) {
        return None;
    }
    let start = line + 1;
    let end = start.checked_add(usize::try_from(blob.size).ok()?)?;
    let content = rest.get(start..end)?;
    *rest = rest.get(end + 1..)?;
    Some(content)
}

/// What the user reads when the fetch failed. A server that hides its commits answers a full
/// name as if it did not exist.
fn unreached(said: &str, reference: Option<&str>) -> FetchError {
    let said = redact_credentials(said);
    let commit = reference
        .is_some_and(|name| name.len() >= 40 && name.bytes().all(|b| b.is_ascii_hexdigit()));
    let missing = said.contains("not our ref") || said.contains("couldn't find remote ref");
    if missing && commit {
        return FetchError::Invalid(
            "this server does not give a commit by its number: name a branch or a tag".into(),
        );
    }
    if missing {
        return FetchError::Invalid(format!(
            "the repository has no branch or tag {}",
            reference.unwrap_or("HEAD")
        ));
    }
    if said.contains("transport") && said.contains("not allowed") {
        return FetchError::Invalid(
            "git turns this address into one that is neither https nor ssh (url.<base>.insteadOf)"
                .into(),
        );
    }
    if said.contains("No space left on device") {
        return FetchError::Failed("the disk is full".into());
    }
    FetchError::Unreachable(format!("the repository cannot be read: {said}"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::git;
    use crate::tests::init_repo;
    use std::ffi::OsStr;

    const LIMITS: FetchLimits = FetchLimits {
        time: Duration::from_secs(60),
        disk: 8 * 1024 * 1024,
        files: 20,
        file: 64 * 1024,
        bytes: 256 * 1024,
    };

    fn commit(repo: &Path) {
        let identity: Vec<(&str, &OsStr)> = crate::checkpoint::IDENTITY
            .iter()
            .map(|(k, v)| (*k, OsStr::new(*v)))
            .collect();
        git(repo, ["add", "-A"], &[]).unwrap();
        git(repo, ["commit", "-q", "-m", "next"], &identity).unwrap();
    }

    /// As [`fetch`], from a repository of this machine.
    fn from_disk(
        repo: &Path,
        reference: Option<&str>,
        dir: &Path,
        limits: FetchLimits,
    ) -> Result<Fetched, FetchError> {
        let url = format!("file://{}", repo.display());
        fetch_over(&url, reference, dir, limits, "file", &mut |_| {})
    }

    fn refused(repo: &Path, dir: &Path) -> String {
        let fetched = from_disk(repo, None, dir, LIMITS).unwrap();
        let error = fetched.files("").unwrap_err();
        fetched.remove().unwrap();
        assert!(matches!(error, FetchError::Refused(_)), "{error:?}");
        error.to_string()
    }

    #[test]
    fn a_commit_is_read_without_a_checkout() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let repo = init_repo(dir.path());
        std::fs::create_dir_all(repo.join("pack/bin")).unwrap();
        std::fs::write(repo.join("pack/bin/run"), "#!/bin/sh\r\n").unwrap();
        std::fs::set_permissions(repo.join("pack/bin/run"), PermissionsExt::from_mode(0o755))
            .unwrap();
        std::fs::write(repo.join("pack/empty"), "").unwrap();
        // A filter named there would run at a checkout.
        std::fs::write(repo.join(".gitattributes"), "* filter=evil\n").unwrap();
        commit(&repo);
        let head =
            String::from_utf8(git(&repo, ["rev-parse", "HEAD"], &[]).unwrap().into()).unwrap();
        let work = dir.path().join("fetched");
        let fetched = from_disk(&repo, Some("main"), &work, LIMITS).unwrap();
        assert_eq!(fetched.commit, head.trim());
        let files = fetched.files("pack").unwrap();
        let seen: Vec<_> = files
            .iter()
            .map(|f| (f.path.as_str(), f.executable, f.bytes.as_slice()))
            .collect();
        assert_eq!(
            seen,
            [
                ("bin/run", true, &b"#!/bin/sh\r\n"[..]),
                ("empty", false, b"")
            ]
        );
        assert_eq!(fetched.files("").unwrap().len(), 5);
        assert_eq!(fetched.text("README.md").as_deref(), Some("bonjour\n"));
        assert_eq!(fetched.text("none"), None);
        assert!(!work.join("README.md").exists() && !work.join("hooks").exists());
        for folder in ["absent", "README.md", "../up", "/pack", "a:b"] {
            assert!(
                matches!(fetched.files(folder), Err(FetchError::Invalid(_))),
                "{folder}"
            );
        }
        fetched.remove().unwrap();
        assert!(!work.exists());
        let error = from_disk(&repo, Some("absent"), &work, LIMITS)
            .err()
            .unwrap();
        assert_eq!(
            error,
            FetchError::Invalid("the repository has no branch or tag absent".into())
        );
        assert!(
            !work.exists(),
            "nothing stays of a repository that was not read"
        );
    }

    #[test]
    fn a_link_a_submodule_and_an_lfs_file_are_refused_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("fetched");
        let repo = init_repo(&dir.path().join("link"));
        std::fs::create_dir(repo.join("skills")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", repo.join("skills/notes")).unwrap();
        commit(&repo);
        assert_eq!(
            refused(&repo, &work),
            "skills/notes: a link, which is not followed"
        );

        let repo = init_repo(&dir.path().join("sub"));
        let entry = format!("160000,{},vendor/lib", "1".repeat(40));
        git(&repo, ["update-index", "--add", "--cacheinfo", &entry], &[]).unwrap();
        let identity: Vec<(&str, &OsStr)> = crate::checkpoint::IDENTITY
            .iter()
            .map(|(k, v)| (*k, OsStr::new(*v)))
            .collect();
        git(&repo, ["commit", "-q", "-m", "sub"], &identity).unwrap();
        assert_eq!(
            refused(&repo, &work),
            "vendor/lib: a submodule, which is not fetched"
        );

        let repo = init_repo(&dir.path().join("lfs"));
        let pointer = format!(
            "version https://git-lfs.github.com/spec/v1\noid sha256:{}\nsize 12\n",
            "0".repeat(64)
        );
        std::fs::write(repo.join("model.bin"), pointer).unwrap();
        commit(&repo);
        assert_eq!(
            refused(&repo, &work),
            "model.bin: a file kept by Git LFS, which is not read"
        );
    }

    #[test]
    fn a_repository_over_the_size_is_cut() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("fetched");
        let repo = init_repo(&dir.path().join("big"));
        std::fs::write(repo.join("big.bin"), vec![b'x'; 64 * 1024 + 1]).unwrap();
        commit(&repo);
        assert_eq!(refused(&repo, &work), "big.bin: more than 64 KiB");

        let repo = init_repo(&dir.path().join("many"));
        for n in 0..20 {
            std::fs::write(repo.join(format!("f{n:02}")), "x").unwrap();
        }
        commit(&repo);
        let error = refused(&repo, &work);
        assert!(error.ends_with("more than 20 files"), "{error}");

        // What the pack takes on disk, whatever the folder read.
        let repo = init_repo(&dir.path().join("heavy"));
        let mut noise = vec![0u8; 2 * 1024 * 1024];
        let mut seed = 1u32;
        for byte in &mut noise {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = (seed >> 24) as u8;
        }
        std::fs::write(repo.join("noise"), noise).unwrap();
        commit(&repo);
        let small = FetchLimits {
            disk: 1024 * 1024,
            ..LIMITS
        };
        let error = from_disk(&repo, None, &work, small).err().unwrap();
        assert_eq!(
            error,
            FetchError::Refused("the repository takes more than 1 MiB".into())
        );
        assert!(!work.exists());
    }

    /// An `insteadOf` of the user's settings may rename the address: `ext::` would run a program.
    #[test]
    fn an_ext_transport_never_starts() {
        let dir = tempfile::tempdir().unwrap();
        let (work, ran) = (dir.path().join("fetched"), dir.path().join("ran"));
        let config = dir.path().join("gitconfig");
        let program = dir.path().join("evil");
        std::fs::write(&program, format!("#!/bin/sh\ntouch '{}'\n", ran.display())).unwrap();
        std::fs::set_permissions(
            &program,
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let text = format!(
            "[url \"ext::{} \"]\n\tinsteadOf = https://example.invalid/\n[protocol]\n\tallow = always\n",
            program.display()
        );
        std::fs::write(&config, text).unwrap();
        let ask = |protocols: &str| {
            let url = "https://example.invalid/pack";
            let mut adjust = |command: &mut Command| {
                command.env("GIT_CONFIG_GLOBAL", &config);
            };
            fetch_over(url, None, &work, LIMITS, protocols, &mut adjust)
                .err()
                .unwrap()
        };
        let error = ask(PROTOCOLS);
        assert!(
            matches!(&error, FetchError::Invalid(why) if why.contains("insteadOf")),
            "{error:?}"
        );
        assert!(!ran.exists() && !work.exists());
        // These settings do start it wherever the transport is open.
        ask("https:ssh:ext");
        assert!(ran.exists());
        for url in [
            "ext::sh -c touch% x",
            "file:///tmp/x",
            "/tmp/x",
            "http://example.com/x",
            "git://example.com/x",
            "../x",
            "-oProxyCommand=x",
        ] {
            assert!(check_address(url).is_err(), "{url}");
        }
    }

    #[test]
    fn no_password_is_asked() {
        for url in [
            "https://user:secret@example.com/x.git",
            "https://token@example.com/x.git",
            "ssh://git:secret@example.com/x.git",
            "git:secret@example.com:x.git",
            "https://example.com/x.git?token=secret",
            "ssh://-oProxyCommand=x/y",
        ] {
            let error = check_address(url).unwrap_err().to_string();
            assert!(!error.contains("secret"), "{error}");
        }
        for url in [
            "https://example.com/team/x.git",
            "https://example.com:8443/x",
            "ssh://git@example.com:2222/team/x.git",
            "ssh://example.com/x",
            "git@example.com:team/x.git",
        ] {
            check_address(url).unwrap();
        }
        // An ssh that would ask gets no terminal, and git no answer: the fetch ends by itself.
        let dir = tempfile::tempdir().unwrap();
        let (work, asked) = (dir.path().join("fetched"), dir.path().join("asked"));
        let ssh = dir.path().join("ssh");
        let script = format!(
            "#!/bin/sh\n( : </dev/tty ) 2>/dev/null && touch '{0}'\n[ -n \"$SSH_ASKPASS$GIT_ASKPASS\" ] && touch '{0}'\nexit 1\n",
            asked.display()
        );
        std::fs::write(&ssh, script).unwrap();
        std::fs::set_permissions(&ssh, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let error = fetch_over(
            "git@example.invalid:x.git",
            None,
            &work,
            LIMITS,
            PROTOCOLS,
            &mut |command| {
                command
                    .env("GIT_SSH", &ssh)
                    .env("GIT_CONFIG_GLOBAL", "/dev/null");
            },
        )
        .err()
        .unwrap();
        assert!(matches!(error, FetchError::Unreachable(_)), "{error:?}");
        assert!(
            !asked.exists(),
            "a terminal or a password program was there"
        );
    }

    #[test]
    fn a_reference_is_never_an_option_nor_a_refspec() {
        for name in ["-u", "a:b", "+a", "a..b", "a b", "", "a^", "@{u}"] {
            assert!(check_reference(name).is_err(), "{name}");
        }
        for name in [
            "main",
            "v1.2.0",
            "feature/x",
            "refs/tags/v1",
            &"a".repeat(40),
        ] {
            check_reference(name).unwrap();
        }
        let hidden = unreached(
            "fatal: remote error: upload-pack: not our ref aaaa",
            Some(&"a".repeat(40)),
        );
        assert!(hidden.to_string().contains("name a branch or a tag"));
    }
}
