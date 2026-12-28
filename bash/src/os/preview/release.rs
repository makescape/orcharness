//! Operations confined to already open directories. Only the macOS
//! implementation currently supports managed release and publication.
use super::*;
use std::io::Write;

#[cfg(target_os = "macos")]
fn plain(file: &File) -> Result<()> {
    use std::ffi::c_void;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
        fn acl_free(acl: *mut c_void) -> c_int;
    }
    const ACL_TYPE_EXTENDED: c_int = 0x100;
    let fd = file.as_raw_fd();
    let mut stat = std::mem::MaybeUninit::uninit();
    // SAFETY: fd is borrowed for these calls. A zero-capacity xattr query
    // writes nothing and a successful fstat fills the supplied stat.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: fstat succeeded. No attribute buffer is passed.
    if unsafe { stat.assume_init().st_flags != 0 } {
        return Err(Error::other("File has special flags"));
    }
    // macOS may add the system's provenance marker automatically, even to
    // an empty file created by our own process. Never copy or clear it.
    const PROVENANCE: &[u8] = b"com.apple.provenance\0";
    let mut keys = [0u8; PROVENANCE.len()];
    // SAFETY: keys is exclusively borrowed for the exact length supplied.
    let size = unsafe { libc::flistxattr(fd, keys.as_mut_ptr().cast(), keys.len(), 0) };
    if size != 0 && (size != keys.len() as isize || keys != PROVENANCE) {
        return Err(Error::other("File has extended attributes"));
    }
    // SAFETY: an ACL obtained from the live descriptor is freed once. An
    // extended ACL would not survive reconstruction from ordinary Git blobs.
    let acl = unsafe { acl_get_fd_np(fd, ACL_TYPE_EXTENDED) };
    if !acl.is_null() {
        // SAFETY: this ACL was just returned by acl_get_fd_np.
        unsafe {
            acl_free(acl);
        }
        return Err(Error::other("File has extended permissions"));
    }
    let error = Error::last_os_error();
    if error.raw_os_error() != Some(libc::ENOENT) {
        return Err(error);
    }
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn plain(_: &File) -> Result<()> {
    Err(ErrorKind::Unsupported.into())
}

fn evidence(file: &File) -> Result<(String, u32)> {
    plain(file)?;
    let info = file.metadata()?;
    if !owned(&info) || info.created()? <= std::time::UNIX_EPOCH || info.mode() & 0o7022 != 0 {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((identity(&info), info.mode() & 0o777))
}

impl Dir {
    pub fn duplicate(&self) -> Result<Dir> {
        self.0.try_clone().map(Dir)
    }

    pub fn plain_dir(&self) -> Result<(String, u32)> {
        evidence(&self.0)
    }

    pub fn plain_file(&self, name: &str) -> Result<(String, u32)> {
        let name = component(name.as_bytes())?;
        let file = self.regular(&name)?;
        let result = evidence(&file)?;
        self.same_regular(&name, &file)?;
        Ok(result)
    }

    pub fn new_dir(&self, name: &str, mode: u32) -> Result<Dir> {
        let part = component(name.as_bytes())?;
        // SAFETY: the name is one component relative to this live descriptor.
        if unsafe { libc::mkdirat(self.0.as_raw_fd(), part.as_ptr(), 0o700) } < 0 {
            return Err(Error::last_os_error());
        }
        let dir = self.child(name)?;
        dir.0
            .set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
        dir.0.sync_all()?;
        self.0.sync_all()?;
        Ok(dir)
    }

    pub fn new_file(&self, name: &str, data: &[u8], mode: u32) -> Result<()> {
        let part = component(name.as_bytes())?;
        let mut file = create_in(&self.0, name)?;
        file.write_all(data)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
        file.sync_all()?;
        self.same_regular(&part, &file)?;
        self.0.sync_all()
    }

    /// Create a private record whose header can identify the file itself.
    /// Validate the empty file before the writer may put any content in it.
    pub fn private_record<T>(
        &self,
        name: &str,
        write: impl FnOnce(&str, &mut File) -> Result<T>,
    ) -> Result<T> {
        let part = component(name.as_bytes())?;
        let mut file = create_in(&self.0, name)?;
        let expected = evidence(&file)?;
        let result = (|| {
            if expected.1 != 0o600 {
                return Err(ErrorKind::PermissionDenied.into());
            }
            self.same_regular(&part, &file)?;
            let value = write(&expected.0, &mut file)?;
            file.sync_all()?;
            if self.plain_file(name)? != expected {
                return Err(ErrorKind::InvalidData.into());
            }
            self.0.sync_all()?;
            Ok(value)
        })();
        if result.is_err() {
            let _ = self.remove_known(name, &expected.0, false);
        }
        result
    }

    pub fn remove_known(&self, name: &str, id: &str, directory: bool) -> Result<()> {
        let part = component(name.as_bytes())?;
        let (current, flags) = if directory {
            (self.child(name)?.plain_dir()?.0, libc::AT_REMOVEDIR)
        } else {
            (self.plain_file(name)?.0, 0)
        };
        if current != id {
            return Err(ErrorKind::InvalidData.into());
        }
        // SAFETY: the descriptor is live and name has one component. Directories
        // must be empty. Neither form descends through a symbolic link.
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), part.as_ptr(), flags) } < 0 {
            return Err(Error::last_os_error());
        }
        self.0.sync_all()
    }

    #[cfg(target_os = "macos")]
    pub fn move_new(&self, name: &str, other: &Self, target: &str) -> Result<()> {
        let from = component(name.as_bytes())?;
        let to = component(target.as_bytes())?;
        // SAFETY: both descriptors and single-component names stay live.
        // Never substitute renameat, which could replace another directory.
        if unsafe {
            libc::renameatx_np(
                self.0.as_raw_fd(),
                from.as_ptr(),
                other.0.as_raw_fd(),
                to.as_ptr(),
                libc::RENAME_EXCL,
            )
        } < 0
        {
            return Err(Error::last_os_error());
        }
        other.0.sync_all()?;
        self.0.sync_all()
    }

    #[cfg(not(target_os = "macos"))]
    pub fn move_new(&self, _: &str, _: &Self, _: &str) -> Result<()> {
        Err(ErrorKind::Unsupported.into())
    }
}
