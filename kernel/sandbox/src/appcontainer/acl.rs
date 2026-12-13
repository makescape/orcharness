//! DACL grants: the capability SID of a path, and the entries that give it access.
//!
//! Only what a DACL allows counts for an AppContainer: Windows ignores an entry that
//! denies a capability (measured on Windows 11, 30/11/2026). A protected path is
//! therefore taken back from a capability by rewriting its DACL without the inherited
//! grant ([`read_only`], [`without_delete_child`]). [`deny_held`] stays for the experimental
//! `sandbox.windows_guard` only, whose denials carry the same defect.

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
    AddAccessAllowedAceEx, AddAce, DeriveCapabilitySidsFromName, EqualSid, GetAce, GetLengthSid,
    InitializeAcl, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, CONTAINER_INHERIT_ACE,
    DACL_SECURITY_INFORMATION, INHERITED_ACE, INHERIT_ONLY_ACE, NO_INHERITANCE, OBJECT_INHERIT_ACE,
    PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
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
/// The inheritance of an entry, without its `INHERITED_ACE` mark.
const INHERITANCE: u8 = (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE | INHERIT_ONLY_ACE) as u8;
const CHILDREN: u8 = (OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE) as u8;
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
    fingerprint_bytes(text.bytes())
}

fn fingerprint_bytes(bytes: impl Iterator<Item = u8>) -> String {
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x0000_0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// Read caps use the exact canonical path, including case and every UTF-16 code
/// unit. The version separates them from legacy caps already written to DACLs.
pub(crate) fn read_capability(path: &Path) -> String {
    let bytes = path.as_os_str().encode_wide().flat_map(u16::to_le_bytes);
    format!("orcharness.read.v2.{}", fingerprint_bytes(bytes))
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
            Err(io::Error::other("capability without a SID"))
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

/// A DACL is read, changed and written back: two threads would lose an entry.
static GRANTS: Mutex<()> = Mutex::new(());

/// Holds [`GRANTS`] for a transaction of several ACL changes (`sandbox.windows_guard`):
/// no other launch of this process writes an ACL meanwhile. Another process (a second
/// host on the machine) is not held back.
pub(crate) fn hold_acls() -> MutexGuard<'static, ()> {
    GRANTS.lock().unwrap_or_else(|p| p.into_inner())
}

/// Refuses `mask` to `sid` on `path`, under a lock the caller holds ([`hold_acls`]): true when the DACL was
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

/// An entry of a DACL, as far as this module reads one.
struct Ace {
    header: *const ACE_HEADER,
    /// `None` for the entry types that do not start with a mask and a SID.
    grant: Option<(u32, PSID)>,
}

/// The entries of `acl`, in its order.
///
/// # Safety
/// `acl` is null or a valid ACL, which outlives the result.
unsafe fn entries(acl: *const ACL) -> Vec<Ace> {
    if acl.is_null() {
        return Vec::new();
    }
    (0..(*acl).AceCount as u32)
        .filter_map(|index| {
            let mut entry: *mut c_void = null_mut();
            if GetAce(acl, index, &mut entry) == 0 {
                return None;
            }
            let header = entry as *const ACE_HEADER;
            // ACCESS_DENIED_ACE has the same layout.
            let grant = matches!((*header).AceType, ALLOWED | DENIED).then(|| {
                let ace = entry as *const ACCESS_ALLOWED_ACE;
                ((*ace).Mask, std::ptr::addr_of!((*ace).SidStart) as PSID)
            });
            Some(Ace { header, grant })
        })
        .collect()
}

/// Leaves `sid` reading and executing `path`, and nothing else: the protected path of a
/// policy. Its DACL stops inheriting, which is where the grant of the writable root
/// came from; every other entry is kept as its own, so the user, orcharness after a
/// card and git keep their rights. A folder passes the same on to what it holds.
pub(crate) fn read_only(path: &Path, sid: &str, folder: bool) -> io::Result<()> {
    let inheritance = if folder { CHILDREN } else { 0 };
    replace(path, sid, &[(READ, inheritance)])
}

/// Takes `FILE_DELETE_CHILD` on `folder` back from `sid`, which could otherwise delete
/// or rename an entry it may not write. What the folder holds still inherits the whole
/// grant: an ordinary file is deleted by its own DELETE right.
pub(crate) fn without_delete_child(folder: &Path, sid: &str) -> io::Result<()> {
    replace(
        folder,
        sid,
        &[
            (MODIFY & !DELETE_CHILD, 0),
            (MODIFY, CHILDREN | INHERIT_ONLY_ACE as u8),
        ],
    )
}

/// Makes `wanted` (rights, inheritance) the only entries of `sid` on `path`. An entry
/// `path` inherits for `sid` cannot be removed alone: the DACL is then protected from
/// inheritance and the other inherited entries copied as its own. A path that already
/// is as wanted is left alone, as Windows spreads a folder's change over its tree.
fn replace(path: &Path, sid: &str, wanted: &[(u32, u8)]) -> io::Result<()> {
    let _grants = hold_acls();
    let sid = LocalSid::parse(sid)?;
    let target = wide(path.as_os_str());
    // SAFETY: `descriptor` owns `dacl` and outlives every entry read from it; the new
    // ACL is a buffer of this function, sized for the entries added to it.
    unsafe {
        let mut dacl: *mut ACL = null_mut();
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        status(GetNamedSecurityInfoW(
            target.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        ))?;
        let result = rewrite(&target, dacl, sid.0, wanted);
        LocalFree(descriptor as HLOCAL);
        result
    }
}

/// The body of [`replace`], between reading the DACL and releasing it.
///
/// # Safety
/// `dacl` is null or a valid ACL, `sid` a valid SID, `target` NUL-terminated.
unsafe fn rewrite(
    target: &[u16],
    dacl: *const ACL,
    sid: PSID,
    wanted: &[(u32, u8)],
) -> io::Result<()> {
    if dacl.is_null() {
        // No DACL is everyone's full access: nothing to take back from.
        return Err(io::Error::other("no DACL"));
    }
    let all = entries(dacl);
    let of_sid = |ace: &Ace| ace.grant.is_some_and(|(_, of)| EqualSid(of, sid) != 0);
    let inherited = |ace: &Ace| (*ace.header).AceFlags & INHERITED_ACE as u8 != 0;
    let mut held: Vec<(u32, u8)> = Vec::new();
    let mut settled = true;
    for ace in all.iter().filter(|ace| of_sid(ace)) {
        settled &= (*ace.header).AceType == ALLOWED && !inherited(ace);
        held.push((
            ace.grant.map_or(0, |(mask, _)| mask),
            (*ace.header).AceFlags & INHERITANCE,
        ));
    }
    let mut expected = wanted.to_vec();
    held.sort_unstable();
    expected.sort_unstable();
    if settled && held == expected {
        return Ok(());
    }
    let protect = all.iter().any(|ace| of_sid(ace) && inherited(ace));
    // Without protection Windows adds the inherited entries back itself.
    let kept: Vec<&Ace> = all
        .iter()
        .filter(|ace| !of_sid(ace) && (protect || !inherited(ace)))
        .collect();
    let added = size_of::<ACCESS_ALLOWED_ACE>() - size_of::<u32>() + GetLengthSid(sid) as usize;
    let size = size_of::<ACL>()
        + kept
            .iter()
            .map(|ace| (*ace.header).AceSize as usize)
            .sum::<usize>()
        + wanted.len() * added;
    let size =
        u16::try_from(size.next_multiple_of(4)).map_err(|_| io::Error::other("DACL too long"))?;
    // DWORD-aligned, as an ACL and its entries must be.
    let mut buffer = vec![0u32; size as usize / 4];
    let acl = buffer.as_mut_ptr() as *mut ACL;
    let revision = (*dacl).AclRevision as u32;
    if InitializeAcl(acl, size as u32, revision) == 0 {
        return Err(io::Error::last_os_error());
    }
    // Canonical order: what refuses first. The copies are the path's own.
    let denial = |ace: &Ace| (*ace.header).AceType == DENIED;
    let ordered = kept
        .iter()
        .filter(|ace| denial(ace))
        .chain(kept.iter().filter(|ace| !denial(ace)));
    for ace in ordered {
        let length = (*ace.header).AceSize as usize;
        let mut copy = vec![0u32; length.div_ceil(4)];
        std::ptr::copy_nonoverlapping(
            ace.header as *const u8,
            copy.as_mut_ptr() as *mut u8,
            length,
        );
        (*(copy.as_mut_ptr() as *mut ACE_HEADER)).AceFlags &= !(INHERITED_ACE as u8);
        if AddAce(acl, revision, u32::MAX, copy.as_ptr().cast(), length as u32) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    for &(mask, inheritance) in wanted {
        if AddAccessAllowedAceEx(acl, revision, inheritance as u32, mask, sid) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    let information = if protect {
        DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION
    } else {
        DACL_SECURITY_INFORMATION
    };
    status(SetNamedSecurityInfoW(
        target.as_ptr() as *mut u16,
        SE_FILE_OBJECT,
        information,
        null_mut(),
        null_mut(),
        acl,
        null(),
    ))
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
    let profiles =
        orcharness_kernel_platform::home_dir().and_then(|h| h.parent().map(Path::to_path_buf));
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
        let Some(home) = orcharness_kernel_platform::home_dir() else {
            return;
        };
        assert!(parents(&home.join("a/b")).is_empty());
        assert_eq!(
            parents(Path::new(r"C:\orcharness\worktrees\t1")),
            [
                PathBuf::from(r"C:\orcharness\worktrees"),
                PathBuf::from(r"C:\orcharness")
            ]
        );
    }
}
