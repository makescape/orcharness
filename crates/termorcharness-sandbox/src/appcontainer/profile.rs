//! The AppContainer profile of a child: name, SID, creation lock, release.

use crate::appcontainer::acl::{fingerprint, path_key, wide_str};
use crate::{SandboxProfile, Services};
use std::io;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Isolation::{
    CreateAppContainerProfile, DeleteAppContainerProfile, DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::PSID;
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

/// Well-known capability `internetClient`: outbound network, on any port.
pub(crate) const INTERNET_CLIENT: &str = "S-1-15-3-1";
/// `SE_GROUP_ENABLED`, missing from windows-sys.
pub(crate) const GROUP_ENABLED: u32 = 4;

/// Name of the AppContainer of a profile: its package SID keeps a kernel from
/// opening the process of another task, or the engine's.
pub(crate) fn container_name(writable: &[PathBuf], services: Services) -> String {
    let kind = if services == Services::Engine {
        "engine"
    } else {
        "kernel"
    };
    let scope: Vec<String> = writable.iter().map(|p| path_key(p)).collect();
    format!("termorcharness.{kind}.{}", fingerprint(&scope.join("|")))
}

/// Forgets the AppContainer of a profile whose children are gone. The grants
/// stay: they serve the next task, and leave with the worktree otherwise.
pub(crate) fn release(profile: &SandboxProfile) {
    let writable: Vec<PathBuf> = profile
        .writable
        .iter()
        .filter_map(|p| termorcharness_platform::canonicalize(p).ok())
        .collect();
    let name = container_name(&writable, profile.services);
    let _profiles = ProfileLock::take();
    // SAFETY: the string is NUL-terminated. A failure only leaves a registry key.
    unsafe { DeleteAppContainerProfile(wide_str(&name).as_ptr()) };
}

/// Deletes the AppContainer profile `name`, waiting `milliseconds` at most for the
/// profile lock, and says why when it could not (`sandbox.windows_trial_launch`'s trial,
/// never run). A profile that does not exist is already gone. [`release`] is unchanged.
pub(crate) fn delete_within(name: &str, milliseconds: u32) -> io::Result<()> {
    const NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
    let _profiles = ProfileLock::take_within(milliseconds)?;
    // SAFETY: the string is NUL-terminated.
    match unsafe { DeleteAppContainerProfile(wide_str(name).as_ptr()) } {
        0 | NOT_FOUND => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// Holds the AppContainer profiles of the session. Windows does not take two
/// changes at once, even of different profiles: they fail with E_UNEXPECTED, a
/// file not found or a registry key marked for deletion. Launchers are separate
/// processes, hence a named mutex, held until the child exists.
pub(crate) struct ProfileLock(HANDLE);

impl ProfileLock {
    pub(crate) fn take() -> io::Result<Self> {
        let name = wide_str(r"Local\termorcharness.appcontainer.profiles");
        // SAFETY: the name is NUL-terminated; the handle is closed on drop.
        unsafe {
            let mutex = CreateMutexW(null(), 0, name.as_ptr());
            if mutex.is_null() {
                return Err(io::Error::last_os_error());
            }
            let lock = Self(mutex);
            // An owner that died leaves the mutex abandoned, and ours.
            match WaitForSingleObject(mutex, 30_000) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(lock),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }

    /// As [`Self::take`], waiting `milliseconds` at most, and saying so when the wait
    /// ran out (`sandbox.windows_trial_launch`'s trial only, never run).
    pub(crate) fn take_within(milliseconds: u32) -> io::Result<Self> {
        let name = wide_str(r"Local\termorcharness.appcontainer.profiles");
        // SAFETY: the name is NUL-terminated; the handle is closed on drop.
        unsafe {
            let mutex = CreateMutexW(null(), 0, name.as_ptr());
            if mutex.is_null() {
                return Err(io::Error::last_os_error());
            }
            let lock = Self(mutex);
            match WaitForSingleObject(mutex, milliseconds) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(lock),
                WAIT_TIMEOUT => Err(io::Error::other("verrou des profils AppContainer occupé")),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // SAFETY: the handle is ours; releasing a mutex not held only fails.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

/// SID of the AppContainer `name`, registered on first use: CreateProcess needs
/// the profile to exist. Freed with `FreeSid`.
pub(crate) fn container_sid(name: &str) -> io::Result<PSID> {
    const ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;
    let text = wide_str(name);
    let mut sid: PSID = null_mut();
    // SAFETY: the strings are NUL-terminated; `sid` is owned by the caller.
    unsafe {
        let mut result = CreateAppContainerProfile(
            text.as_ptr(),
            text.as_ptr(),
            text.as_ptr(),
            null(),
            0,
            &mut sid,
        );
        if result == ALREADY_EXISTS {
            result = DeriveAppContainerSidFromAppContainerName(text.as_ptr(), &mut sid);
        }
        match result {
            0 => Ok(sid),
            code => Err(io::Error::from_raw_os_error(code)),
        }
    }
}

/// Windows points TEMP and TMP of an AppContainer at this folder, whatever
/// `set_home` asked, and creates it only under the real profile. Without it,
/// SQLite fails on its first temporary file. A failure changes nothing for the child.
pub(crate) fn create_temporary_folder(container: &str) {
    if let Some(data) = std::env::var_os("LOCALAPPDATA") {
        let folder = Path::new(&data).join("Packages").join(container);
        let _ = std::fs::create_dir_all(folder.join("AC").join("Temp"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_depends_on_the_path_only() {
        assert_eq!(fingerprint("a"), fingerprint("a"));
        assert_ne!(fingerprint("a"), fingerprint("b"));
        assert_eq!(fingerprint("").len(), 16);
    }
}
