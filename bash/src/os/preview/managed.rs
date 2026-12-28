//! Stricter descriptor checks for the managed checkout inventory.
use super::*;

const PROJECT_LOCK: &str = "termorch-apply.lock";

fn regular(info: &Metadata, dir: &Dir) -> Result<()> {
    if !info.is_file()
        || info.nlink() != 1
        || !owned(info)
        || info.dev() != dir.0.metadata()?.dev()
        || info.mode() & 0o7000 != 0
    {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(())
}

/// The lock, or `WouldBlock` once somebody else has really held it. A command started by
/// another thread has this process's descriptors, a lock just released among them, until it
/// runs its program: that instant is waited out instead of telling the user "busy".
fn lock_settled(file: &File) -> Result<()> {
    const STEP: std::time::Duration = std::time::Duration::from_millis(10);
    const STEPS: u32 = 50;
    for _ in 0..STEPS {
        match lock(file) {
            Err(error) if error.kind() == ErrorKind::WouldBlock => std::thread::sleep(STEP),
            other => return other,
        }
    }
    lock(file)
}

impl Dir {
    /// Only known local filesystems. In particular a network mount or a
    /// filesystem that cannot report stable birth times is not eligible.
    pub fn local(&self) -> Result<bool> {
        let mut info = std::mem::MaybeUninit::uninit();
        // SAFETY: the live directory owns the fd, fstatfs initializes info on success.
        if unsafe { libc::fstatfs(self.0.as_raw_fd(), info.as_mut_ptr()) } != 0 {
            return Err(Error::last_os_error());
        }
        // SAFETY: fstatfs returned success.
        let info = unsafe { info.assume_init() };
        #[cfg(target_os = "macos")]
        let local = info.f_flags & libc::MNT_LOCAL as u32 != 0;
        #[cfg(target_os = "linux")]
        let local = matches!(
            info.f_type as u32,
            0xef53 | 0x58465342 | 0x9123683e | 0x01021994
        );
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let local = false;
        Ok(local)
    }

    pub fn same_device(&self, parent: &Self) -> Result<bool> {
        Ok(self.0.metadata()?.dev() == parent.0.metadata()?.dev())
    }

    pub fn changed_at(&self) -> Result<(i64, i64)> {
        let info = self.0.metadata()?;
        Ok((info.ctime(), info.ctime_nsec()))
    }

    pub(super) fn same_regular(&self, name: &CStr, file: &File) -> Result<Metadata> {
        let info = file.metadata()?;
        regular(&info, self)?;
        let current = self.stat(name)?;
        if current.st_mode & libc::S_IFMT != libc::S_IFREG
            || i128::from(current.st_dev) != i128::from(info.dev())
            || i128::from(current.st_ino) != i128::from(info.ino())
        {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok(info)
    }

    pub(super) fn regular(&self, name: &CStr) -> Result<File> {
        let item = self.stat(name)?;
        if item.st_mode & libc::S_IFMT != libc::S_IFREG || item.st_nlink != 1 {
            return Err(ErrorKind::InvalidData.into());
        }
        let file = self.open(name, libc::O_NONBLOCK | libc::O_NOCTTY)?;
        self.same_regular(name, &file)?;
        Ok(file)
    }

    /// The project lock also used by Kernel. Checks never create this file. Another holder
    /// is an error, but not one that is already letting go (`lock_settled`).
    pub fn project_lock(&self, create: bool) -> Result<File> {
        if create && self.absent(PROJECT_LOCK) {
            match create_in(&self.0, PROJECT_LOCK) {
                Ok(_) => self.0.sync_all()?,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        let file = self.regular(c"termorch-apply.lock")?;
        lock_settled(&file)?;
        self.check_lock(&file)?;
        Ok(file)
    }

    pub fn check_lock(&self, file: &File) -> Result<()> {
        self.same_regular(c"termorch-apply.lock", file).map(|_| ())
    }

    /// Read all bytes or none. Check the original name and the file again
    /// after the read, including the executable bit and modification times.
    pub fn checked_file(&self, name: &str, max: usize) -> Result<(Vec<u8>, bool)> {
        let name = component(name.as_bytes())?;
        let file = self.regular(&name)?;
        let before = file.metadata()?;
        if before.len() > max as u64 {
            return Err(ErrorKind::FileTooLarge.into());
        }
        let mut bytes = Vec::with_capacity(before.len() as usize);
        (&file).take(max as u64 + 1).read_to_end(&mut bytes)?;
        let after = self.same_regular(&name, &file)?;
        if before.len() != bytes.len() as u64
            || before.len() != after.len()
            || before.mode() != after.mode()
            || before.modified()? != after.modified()?
            || before.ctime() != after.ctime()
            || before.ctime_nsec() != after.ctime_nsec()
        {
            return Err(ErrorKind::InvalidData.into());
        }
        Ok((bytes, is_executable(&after)))
    }

    /// Create exactly one child of this open directory. A later caller
    /// cannot redirect the creation through a different parent path.
    pub fn ensure_child(&self, name: &str) -> Result<Self> {
        let part = component(name.as_bytes())?;
        // SAFETY: the directory owns this descriptor and part is one valid component.
        if unsafe { libc::mkdirat(self.0.as_raw_fd(), part.as_ptr(), 0o700) } < 0 {
            let error = Error::last_os_error();
            if error.kind() != ErrorKind::AlreadyExists {
                return Err(error);
            }
        }
        self.child(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    /// A copy of the descriptor, as a command being started has, keeps the lock after its
    /// owner let go. It is waited for; a holder that stays is still refused.
    #[test]
    fn a_lock_being_released_is_waited_for_and_a_held_one_is_refused() {
        let folder = tempfile::tempdir().unwrap();
        let dir = Dir::root(&folder.path().canonicalize().unwrap()).unwrap();
        let first = dir.project_lock(true).unwrap();
        let inherited = first.try_clone().unwrap();
        drop(first);
        let starting = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(inherited);
        });
        let held = dir.project_lock(false).unwrap();
        starting.join().unwrap();
        let asked = Instant::now();
        assert_eq!(
            dir.project_lock(false).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
        assert!(asked.elapsed() < Duration::from_secs(5));
        drop(held);
        dir.project_lock(false).unwrap();
    }
}
