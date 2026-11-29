//! DACL grants: the capability SID of a path, and the entries that give it access.

use crate::SandboxError;
use std::ffi::{c_void, OsStr};
use std::io;
use std::mem::zeroed;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, MutexGuard};
use windows_sys::Win32::Foundation::{LocalFree, HLOCAL};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW,
    SetNamedSecurityInfoW, ACCESS_MODE, DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS,
    SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP,
};
use windows_sys::Win32::Security::{
    DeriveCapabilitySidsFromName, EqualSid, GetAce, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
    DACL_SECURITY_INFORMATION, NO_INHERITANCE, PSECURITY_DESCRIPTOR, PSID,
    SUB_CONTAINERS_AND_OBJECTS_INHERIT,
};

/// Read, write, execute and delete, without the rights on the DACL itself.
pub(crate) const MODIFY: u32 = 0x0013_01FF;
/// Read and execute.
pub(crate) const READ: u32 = 0x0012_00A9;
/// `stat` on a directory, which git and cmd need on every parent of their
/// working directory: READ_CONTROL, FILE_TRAVERSE, FILE_READ_ATTRIBUTES, SYNCHRONIZE.
pub(crate) const ATTRIBUTES: u32 = 0x0012_00A0;
/// Every way to change a file or a folder: FILE_WRITE_DATA (add a file),
/// FILE_APPEND_DATA (add a folder), FILE_WRITE_EA, FILE_DELETE_CHILD,
/// FILE_WRITE_ATTRIBUTES, DELETE (also needed to rename), WRITE_DAC, WRITE_OWNER.
/// Reading stays.
pub(crate) const WRITE: u32 = 0x000D_0156;
/// DELETE alone: removing or renaming the entry itself (`sandbox.windows_guard`, on
/// a `.git` directory whose children must stay writable).
pub(crate) const DELETE: u32 = 0x0001_0000;
/// FILE_DELETE_CHILD on a folder deletes or renames any of its entries, even
/// one whose own DACL denies DELETE: denied on the folder of a protected path.
pub(crate) const DELETE_CHILD: u32 = 0x0000_0040;
/// ACE types of a DACL entry.
const ALLOWED: u8 = 0;
const DENIED: u8 = 1;

pub(crate) fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

pub(crate) fn wide_str(text: &str) -> Vec<u16> {
    wide(OsStr::new(text))
}

pub(crate) fn grant_error(path: &Path, error: impl std::fmt::Display) -> SandboxError {
    SandboxError::Grant(path.to_path_buf(), error.to_string())
}

/// FNV-1a, stable across runs and builds: names derived from it must not change.
pub(crate) fn fingerprint(text: &str) -> String {
    let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{hash:016x}")
}

pub(crate) fn path_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// A SID owned by the system allocator, released on drop.
pub(crate) struct LocalSid(pub(crate) PSID);

impl LocalSid {
    pub(crate) fn parse(text: &str) -> io::Result<Self> {
        let mut sid: PSID = null_mut();
        // SAFETY: the string is NUL-terminated; `sid` is owned by the result.
        if unsafe { ConvertStringSidToSidW(wide_str(text).as_ptr(), &mut sid) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sid))
    }

    fn text(&self) -> io::Result<String> {
        // SAFETY: `self.0` is a valid SID; the string is freed after the copy.
        unsafe {
            let mut text = null_mut();
            if ConvertSidToStringSidW(self.0, &mut text) == 0 {
                return Err(io::Error::last_os_error());
            }
            let length = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text as HLOCAL);
            Ok(sid)
        }
    }
}

impl Drop for LocalSid {
    fn drop(&mut self) {
        // SAFETY: allocated by the system with LocalAlloc.
        unsafe { LocalFree(self.0 as HLOCAL) };
    }
}

/// SID of the capability `name`, as a string.
pub(crate) fn capability(name: &str) -> io::Result<String> {
    // SAFETY: both arrays are allocated by the call, and released here with
    // the SIDs they hold.
    unsafe {
        let (mut groups, mut group_count): (*mut PSID, u32) = (null_mut(), 0);
        let (mut sids, mut sid_count): (*mut PSID, u32) = (null_mut(), 0);
        if DeriveCapabilitySidsFromName(
            wide_str(name).as_ptr(),
            &mut groups,
            &mut group_count,
            &mut sids,
            &mut sid_count,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let text = if sid_count > 0 {
            LocalSid(*sids).text()
        } else {
            Err(io::Error::other("capacité sans SID"))
        };
        for i in 1..sid_count as usize {
            LocalFree(*sids.add(i) as HLOCAL);
        }
        for i in 0..group_count as usize {
            LocalFree(*groups.add(i) as HLOCAL);
        }
        LocalFree(sids as HLOCAL);
        LocalFree(groups as HLOCAL);
        text
    }
}

/// True when the DACL already has an entry of type `kind` for `mask` and `sid`.
///
/// # Safety
/// `acl` is null or a valid ACL, `sid` a valid SID.
unsafe fn holds(acl: *const ACL, sid: PSID, mask: u32, kind: u8) -> bool {
    if acl.is_null() {
        return false;
    }
    (0..(*acl).AceCount as u32).any(|index| {
        let mut entry: *mut c_void = null_mut();
        if GetAce(acl, index, &mut entry) == 0 {
            return false;
        }
        if (*(entry as *const ACE_HEADER)).AceType != kind {
            return false;
        }
        // ACCESS_DENIED_ACE has the same layout.
        let ace = entry as *const ACCESS_ALLOWED_ACE;
        let ace_sid = std::ptr::addr_of!((*ace).SidStart) as PSID;
        (*ace).Mask & mask == mask && EqualSid(ace_sid, sid) != 0
    })
}

/// Adds `mask` for `sid` on `path`. Windows spreads an inherited entry over the
/// existing tree, so a path that already holds it is left alone.
pub(crate) fn grant(path: &Path, sid: &str, mask: u32, inherit: bool) -> io::Result<()> {
    add_entry(path, sid, mask, inherit, (GRANT_ACCESS, ALLOWED))
}

/// Refuses `mask` to `sid` on `path`. An explicit denial comes before the
/// entries `path` inherits, so it wins over the grant of a writable root; a
/// process without `sid`, the user's own included, is not concerned.
pub(crate) fn deny(path: &Path, sid: &str, mask: u32, inherit: bool) -> io::Result<()> {
    add_entry(path, sid, mask, inherit, (DENY_ACCESS, DENIED))
}

/// A DACL is read, changed and written back: two threads would lose an entry.
static GRANTS: Mutex<()> = Mutex::new(());

/// Holds [`GRANTS`] for a transaction of several ACL changes (`sandbox.windows_guard`):
/// no other launch of this process writes an ACL meanwhile. Another process (a second
/// host on the machine) is not held back.
pub(crate) fn hold_acls() -> MutexGuard<'static, ()> {
    GRANTS.lock().unwrap_or_else(|p| p.into_inner())
}

/// [`deny`] under a lock the caller holds ([`hold_acls`]): true when the DACL was
/// written, false when the entry was there already.
pub(crate) fn deny_held(
    held: &MutexGuard<'static, ()>,
    path: &Path,
    sid: &str,
    mask: u32,
    inherit: bool,
) -> io::Result<bool> {
    add_entry_locked(held, path, sid, mask, inherit, (DENY_ACCESS, DENIED))
}

fn status(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// The DACL of a path as it was before a change, to be written back if what follows
/// fails (`sandbox.windows_guard`, never executed). Written back as `add_entry` writes
/// its own: through `SetNamedSecurityInfoW`, which keeps the explicit entries given and
/// derives the inherited ones from the parent again, so the explicit entries of the path
/// return to what they were. Read and written back under a lock the caller holds.
pub(crate) struct SavedDacl {
    path: Vec<u16>,
    dacl: *mut ACL,
    descriptor: PSECURITY_DESCRIPTOR,
}

impl SavedDacl {
    pub(crate) fn read(_held: &MutexGuard<'static, ()>, path: &Path) -> io::Result<Self> {
        let target = wide(path.as_os_str());
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: `target` is NUL-terminated; `descriptor` owns `dacl`, freed on drop.
        status(unsafe {
            GetNamedSecurityInfoW(
                target.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        })?;
        Ok(Self {
            path: target,
            dacl,
            descriptor,
        })
    }

    pub(crate) fn restore(&self, _held: &MutexGuard<'static, ()>) -> io::Result<()> {
        // SAFETY: `self.dacl` lives in `self.descriptor`, alive until drop.
        status(unsafe {
            SetNamedSecurityInfoW(
                self.path.as_ptr() as *mut u16,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                self.dacl,
                null(),
            )
        })
    }
}

impl Drop for SavedDacl {
    fn drop(&mut self) {
        // SAFETY: allocated by GetNamedSecurityInfoW with LocalAlloc.
        unsafe { LocalFree(self.descriptor as HLOCAL) };
    }
}

fn add_entry(
    path: &Path,
    sid: &str,
    mask: u32,
    inherit: bool,
    entry: (ACCESS_MODE, u8),
) -> io::Result<()> {
    let grants = GRANTS.lock().unwrap_or_else(|p| p.into_inner());
    add_entry_locked(&grants, path, sid, mask, inherit, entry).map(drop)
}

/// [`add_entry`] with [`GRANTS`] already held by the caller (`held`); true when it
/// wrote the DACL, false when the entry was there already.
fn add_entry_locked(
    _held: &MutexGuard<'static, ()>,
    path: &Path,
    sid: &str,
    mask: u32,
    inherit: bool,
    (mode, kind): (ACCESS_MODE, u8),
) -> io::Result<bool> {
    let sid = LocalSid::parse(sid)?;
    let target = wide(path.as_os_str());
    let check = |code: u32| match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    };
    // SAFETY: `descriptor` owns `dacl` and outlives its use; `merged` is
    // allocated by SetEntriesInAclW and freed here.
    unsafe {
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        check(GetNamedSecurityInfoW(
            target.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        ))?;
        let result = if holds(dacl, sid.0, mask, kind) {
            Ok(false)
        } else {
            let mut access: EXPLICIT_ACCESS_W = zeroed();
            access.grfAccessPermissions = mask;
            access.grfAccessMode = mode;
            access.grfInheritance = if inherit {
                SUB_CONTAINERS_AND_OBJECTS_INHERIT
            } else {
                NO_INHERITANCE
            };
            access.Trustee.TrusteeForm = TRUSTEE_IS_SID;
            access.Trustee.TrusteeType = TRUSTEE_IS_WELL_KNOWN_GROUP;
            access.Trustee.ptstrName = sid.0 as *mut u16;
            let mut merged: *mut ACL = null_mut();
            check(SetEntriesInAclW(1, &access, dacl, &mut merged))
                .and_then(|()| {
                    let set = check(SetNamedSecurityInfoW(
                        target.as_ptr() as *mut u16,
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        null_mut(),
                        null_mut(),
                        merged,
                        null(),
                    ));
                    LocalFree(merged as HLOCAL);
                    set
                })
                .map(|()| true)
        };
        LocalFree(descriptor as HLOCAL);
        result
    }
}

/// Parents worth a `stat` grant: not the drive root, and nothing at or above
/// the user's profile, whose directories stay out of reach.
pub(crate) fn parents(path: &Path) -> Vec<PathBuf> {
    let profiles = codeharness_platform::home_dir().and_then(|h| h.parent().map(Path::to_path_buf));
    path.ancestors()
        .skip(1)
        .filter(|parent| parent.parent().is_some())
        .filter(|parent| !profiles.as_ref().is_some_and(|p| parent.starts_with(p)))
        .map(Path::to_path_buf)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_and_the_drive_root_get_no_stat_grant() {
        let Some(home) = codeharness_platform::home_dir() else {
            return;
        };
        assert!(parents(&home.join("a/b")).is_empty());
        assert_eq!(
            parents(Path::new(r"C:\codeharness\worktrees\t1")),
            [
                PathBuf::from(r"C:\codeharness\worktrees"),
                PathBuf::from(r"C:\codeharness")
            ]
        );
    }
}
