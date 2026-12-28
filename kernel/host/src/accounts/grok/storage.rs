//! Private account files and a stable interprocess lock for each managed grant.
use super::AccountId;
use serde::Serialize;
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const FILE_LIMIT: u64 = 256 * 1024;
const UNREADABLE: &str = "Cannot read the private Grok account file.";
const UNSAFE_DIR: &str = "Grok credentials require a private directory without symbolic links.";
const UNWRITABLE: &str = "Cannot write the private Grok account file.";
const BUSY: &str = "The Grok account is busy. Try again.";

pub(super) struct Store {
    root: PathBuf,
    pub(super) directory: PathBuf,
}

pub(super) fn managed(data_dir: &Path, account: &AccountId) -> Store {
    let root = root(data_dir);
    Store {
        directory: root.join(account.as_str()),
        root,
    }
}

pub(super) fn root(data_dir: &Path) -> PathBuf {
    data_dir.join("grok-home")
}

impl Store {
    pub(super) fn exists(&self) -> Result<bool, String> {
        Ok(directory(&self.root, true)? && directory(&self.directory, true)?)
    }

    /// The tokens an earlier version kept itself: never read any more.
    fn former_login(&self) -> PathBuf {
        self.directory.join("credentials.json")
    }

    pub(super) fn has_former_login(&self) -> Result<bool, String> {
        Ok(self.exists()? && self.former_login().is_file())
    }

    pub(super) fn clear_former_login(&self) -> Result<(), String> {
        match self.exists()? {
            true => remove_private(&self.former_login()),
            false => Ok(()),
        }
    }

    pub(super) fn ensure(&self) -> Result<(), String> {
        ensure_private_directory(&self.root)?;
        ensure_private_directory(&self.directory)
    }

    pub(super) fn reserve(&self) -> Result<bool, String> {
        ensure_private_directory(&self.root)?;
        create_private_directory(&self.directory)
    }

    pub(super) fn lock_existing(&self) -> Result<Option<File>, String> {
        if !self.exists()? {
            return Ok(None);
        }
        self.lock().map(Some)
    }

    pub(super) fn lock(&self) -> Result<File, String> {
        self.ensure()?;
        let mut options = no_links();
        let file = orcharness_kernel_platform::private_file(
            options.read(true).write(true).create(true).truncate(false),
        )
        .open(self.directory.join("credentials.lock"))
        .map_err(|_| UNREADABLE)?;
        require_file(&file, FileKind::Private)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(TryLockError::WouldBlock) => return Err(BUSY.into()),
                Err(_) => return Err(UNREADABLE.into()),
            }
        }
    }
}

pub(super) fn write_private(path: &Path, value: &impl Serialize) -> Result<(), String> {
    reject_link(path)?;
    let dir = path.parent().ok_or(UNWRITABLE)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(|_| UNWRITABLE)?;
    serde_json::to_writer(temp.as_file_mut(), value).map_err(|_| UNWRITABLE)?;
    temp.as_file().sync_all().map_err(|_| UNWRITABLE)?;
    temp.persist(path).map_err(|_| UNWRITABLE)?;
    sync_directory(dir)
}

pub(super) fn remove_private(path: &Path) -> Result<(), String> {
    reject_link(path)?;
    match std::fs::remove_file(path) {
        Ok(()) => sync_directory(path.parent().ok_or(UNWRITABLE)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(UNWRITABLE.into()),
    }
}

fn create_private_directory(dir: &Path) -> Result<bool, String> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => {
            orcharness_kernel_platform::restrict_dir(dir).map_err(|_| UNSAFE_DIR)?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(_) => Err(UNSAFE_DIR.into()),
    }
}

fn ensure_private_directory(dir: &Path) -> Result<(), String> {
    create_private_directory(dir)?;
    if directory(dir, true)? {
        Ok(())
    } else {
        Err(UNSAFE_DIR.into())
    }
}

fn sync_directory(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    File::open(dir)
        .and_then(|file| file.sync_all())
        .map_err(|_| UNWRITABLE)?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

pub(super) fn directory(path: &Path, private: bool) -> Result<bool, String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if private && (meta.mode() & 0o077 != 0 || meta.uid() != unsafe { libc::geteuid() })
                {
                    return Err(UNSAFE_DIR.into());
                }
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const REPARSE_POINT: u32 = 0x0000_0400;
                if meta.file_attributes() & REPARSE_POINT != 0 {
                    return Err(UNSAFE_DIR.into());
                }
            }
            #[cfg(not(unix))]
            let _ = private;
            Ok(true)
        }
        Ok(_) => Err(UNSAFE_DIR.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(UNSAFE_DIR.into()),
    }
}

#[cfg(unix)]
fn only_owner_writes(dir: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(dir).is_ok_and(|meta| {
        meta.is_dir() && meta.mode() & 0o022 == 0 && meta.uid() == unsafe { libc::geteuid() }
    })
}

#[cfg(not(unix))]
fn only_owner_writes(_dir: &Path) -> bool {
    false
}

fn no_links() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(OPEN_REPARSE_POINT);
    }
    options
}

fn reject_link(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err(UNREADABLE.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(UNREADABLE.into()),
    }
}

enum FileKind {
    Private,
    Catalog,
    CatalogInPrivateDir,
}

fn require_file(file: &File, kind: FileKind) -> Result<(), String> {
    let meta = file.metadata().map_err(|_| UNREADABLE)?;
    if !meta.is_file() {
        return Err(UNREADABLE.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let forbidden = match kind {
            FileKind::Private => 0o077,
            FileKind::Catalog => 0o022,
            FileKind::CatalogInPrivateDir => 0o002,
        };
        if meta.mode() & forbidden != 0
            || meta.nlink() > 1
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(UNREADABLE.into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & REPARSE_POINT != 0 {
            return Err(UNREADABLE.into());
        }
    }
    #[cfg(not(unix))]
    let _ = kind;
    Ok(())
}

pub(super) fn read_private(path: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    read_file(path, FileKind::Private)
}

/// The CLI creates its folder and model metadata with the user's umask (often
/// 0755 and 0644, or 0664). The catalog holds no secret: what matters is that
/// nobody else can write it. Only a private parent makes up for a group-writable
/// file, and a folder others can write leaves only a private file trusted.
pub(super) fn read_model_cache(dir: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    if !directory(dir, false)? {
        return Ok(None);
    }
    let kind = if directory(dir, true) == Ok(true) {
        FileKind::CatalogInPrivateDir
    } else if only_owner_writes(dir) {
        FileKind::Catalog
    } else {
        FileKind::Private
    };
    read_file(&dir.join("models_cache.json"), kind)
}

fn read_file(path: &Path, kind: FileKind) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let file = match no_links().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNREADABLE.into()),
    };
    require_file(&file, kind)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(FILE_LIMIT as usize + 1));
    file.take(FILE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| UNREADABLE)?;
    if bytes.len() as u64 > FILE_LIMIT {
        return Err(UNREADABLE.into());
    }
    Ok(Some(bytes))
}
