//! Private account files and a stable interprocess lock for each managed grant.
use super::{bearer, credential_chars, oidc, AccountId, Credentials, Login, Stored, CANCELLED};
use chrono::{DateTime, Utc};
use orcharness_kernel_core::engine_env::SecretValue;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::collections::BTreeMap;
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

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
enum Disk<'a> {
    Credentials {
        #[serde(borrow)]
        access: &'a str,
        #[serde(borrow)]
        refresh: &'a str,
        issued: DateTime<Utc>,
        expires: DateTime<Utc>,
    },
    SignInRequired,
}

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

    fn path(&self) -> PathBuf {
        self.directory.join("credentials.json")
    }

    pub(super) fn reserve(&self) -> Result<bool, String> {
        ensure_private_directory(&self.root)?;
        create_private_directory(&self.directory)
    }

    pub(super) fn lock_existing(&self) -> Result<Option<File>, String> {
        if !self.exists()? {
            return Ok(None);
        }
        self.lock(None).map(Some)
    }

    pub(super) fn lock(&self, login: Option<&Login>) -> Result<File, String> {
        ensure_private_directory(&self.root)?;
        ensure_private_directory(&self.directory)?;
        let mut options = no_links();
        let file = orcharness_kernel_platform::private_file(
            options.read(true).write(true).create(true).truncate(false),
        )
        .open(self.directory.join("credentials.lock"))
        .map_err(|_| UNREADABLE)?;
        require_file(&file, FileKind::Private)?;
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            if login.is_some_and(Login::is_cancelled) {
                return Err(CANCELLED.into());
            }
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

    pub(super) fn read(&self) -> Result<Option<Stored>, String> {
        if !self.exists()? {
            return Ok(None);
        }
        let Some(bytes) = read_private(&self.path())? else {
            return Ok(None);
        };
        let disk: Disk<'_> = serde_json::from_slice(&bytes).map_err(|_| UNREADABLE)?;
        match disk {
            Disk::Credentials {
                access,
                refresh,
                issued,
                expires,
            } if bearer(access) && credential_chars(refresh) && expires > issued => {
                Ok(Some(Stored::Credentials(Credentials {
                    access: SecretValue::new(access.to_owned()),
                    refresh: SecretValue::new(refresh.to_owned()),
                    issued,
                    expires,
                })))
            }
            Disk::SignInRequired => Ok(Some(Stored::SignInRequired)),
            _ => Err(UNREADABLE.into()),
        }
    }

    pub(super) fn save(&self, value: &Stored) -> Result<(), String> {
        let disk = match value {
            Stored::Credentials(tokens) => Disk::Credentials {
                access: tokens.access.expose(),
                refresh: tokens.refresh.expose(),
                issued: tokens.issued,
                expires: tokens.expires,
            },
            Stored::SignInRequired => Disk::SignInRequired,
        };
        write_private(&self.path(), &disk)
    }

    pub(super) fn clear(&self) -> Result<(), String> {
        remove_private(&self.path())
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

pub(super) fn read_cli(home: &Path) -> Result<Option<(SecretValue, DateTime<Utc>)>, String> {
    let dir = home.join(".grok");
    if !directory(&dir, false)? {
        return Ok(None);
    }
    let Some(bytes) = read_private(&dir.join("auth.json"))? else {
        return Ok(None);
    };
    // Borrow only the expected entry. Other credential types, emails and embedded
    // refresh tokens are never deserialized into allocations.
    let entries: BTreeMap<&str, &RawValue> =
        serde_json::from_slice(&bytes).map_err(|_| UNREADABLE)?;
    let entry = format!("{}::{}", oidc::ISSUER, oidc::CLIENT_ID);
    let Some(entry) = entries.get(entry.as_str()) else {
        return Ok(None);
    };
    #[derive(Deserialize)]
    struct Cli<'a> {
        key: &'a str,
        auth_mode: &'a str,
        oidc_issuer: &'a str,
        oidc_client_id: &'a str,
        create_time: DateTime<Utc>,
        expires_at: DateTime<Utc>,
    }
    let entry: Cli<'_> = serde_json::from_str(entry.get()).map_err(|_| UNREADABLE)?;
    Ok((entry.auth_mode == "oidc"
        && entry.oidc_issuer == oidc::ISSUER
        && entry.oidc_client_id == oidc::CLIENT_ID
        && entry.expires_at > entry.create_time
        && bearer(entry.key))
    .then(|| (SecretValue::new(entry.key.to_owned()), entry.expires_at)))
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

/// The model catalog the harness read itself, beside the accounts' folders.
pub(super) fn read_catalog(data_dir: &Path) -> Result<Option<Zeroizing<Vec<u8>>>, String> {
    let root = root(data_dir);
    if !directory(&root, true)? {
        return Ok(None);
    }
    read_private(&root.join("models.json"))
}

pub(super) fn write_catalog(data_dir: &Path, catalog: &impl Serialize) -> Result<(), String> {
    let root = root(data_dir);
    ensure_private_directory(&root)?;
    write_private(&root.join("models.json"), catalog)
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
