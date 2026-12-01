//! Windows side of the private files: a protected DACL for the user and SYSTEM.
use super::LocalTime;
use std::ffi::{c_void, OsStr};
use std::io;
use std::mem::size_of;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE, HLOCAL, SYSTEMTIME};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
    GetNamedSecurityInfoW, SetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    AddAce, GetAce, GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetTokenInformation,
    InitializeAcl, TokenUser, ACE_HEADER, ACL, ACL_REVISION, DACL_SECURITY_INFORMATION,
    INHERITED_ACE, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, SE_DACL_PROTECTED,
    TOKEN_QUERY, TOKEN_USER,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

const TIME_ZONE_ID_STANDARD: u32 = 1;
const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

fn wide(text: &OsStr) -> Vec<u16> {
    text.encode_wide().chain(Some(0)).collect()
}

fn check(code: u32) -> io::Result<()> {
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code as i32)),
    }
}

/// SID of the current user, as a string (`S-1-5-21-…`).
pub fn user_sid() -> io::Result<String> {
    // SAFETY: the buffer outlives the TOKEN_USER read from it; every handle
    // and string returned by the system is released here.
    unsafe {
        let mut token: HANDLE = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut size = 0u32;
        GetTokenInformation(token, TokenUser, null_mut(), 0, &mut size);
        // u64 storage: TOKEN_USER holds pointers.
        let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
        let done = GetTokenInformation(
            token,
            TokenUser,
            buffer.as_mut_ptr() as *mut c_void,
            size,
            &mut size,
        );
        let error = io::Error::last_os_error();
        CloseHandle(token);
        if done == 0 {
            return Err(error);
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let length = (0..).take_while(|&i| *text.add(i) != 0).count();
        let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text as HLOCAL);
        Ok(sid)
    }
}

fn is_protected(path: &[u16]) -> io::Result<bool> {
    // SAFETY: `descriptor` is allocated by the call and freed right after use.
    unsafe {
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        check(GetNamedSecurityInfoW(
            path.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        ))?;
        let (mut control, mut revision) = (0u16, 0u32);
        let done = GetSecurityDescriptorControl(descriptor, &mut control, &mut revision);
        let error = io::Error::last_os_error();
        LocalFree(descriptor as HLOCAL);
        if done == 0 {
            return Err(error);
        }
        Ok(control & SE_DACL_PROTECTED != 0)
    }
}

/// The entries of `acl` that `keep` selects, as (entry, size).
///
/// # Safety
/// `acl` is null or a valid ACL, which must outlive the returned pointers.
unsafe fn entries(acl: *const ACL, keep: impl Fn(&ACE_HEADER) -> bool) -> Vec<(*mut c_void, u32)> {
    if acl.is_null() {
        return Vec::new();
    }
    (0..(*acl).AceCount as u32)
        .filter_map(|index| {
            let mut entry: *mut c_void = null_mut();
            if GetAce(acl, index, &mut entry) == 0 {
                return None;
            }
            let header = &*(entry as *const ACE_HEADER);
            keep(header).then_some((entry, header.AceSize as u32))
        })
        .collect()
}

/// Protected DACL: the user and SYSTEM, inherited below a directory, plus the
/// entries set on the path itself, such as sandbox grants made before it became
/// private. A path already protected is left alone: rewriting it would walk the
/// whole tree beneath.
pub(crate) fn protect(path: &Path, directory: bool) -> io::Result<()> {
    let target = wide(path.as_os_str());
    if is_protected(&target)? {
        return Ok(());
    }
    let inherit = if directory { "OICI" } else { "" };
    let sid = user_sid()?;
    let sddl = format!("D:P(A;{inherit};FA;;;{sid})(A;{inherit};FA;;;SY)");
    // SAFETY: both descriptors own the ACLs read from them and are freed last;
    // `merged` is u64-aligned and sized for every entry copied into it.
    unsafe {
        let mut current: PSECURITY_DESCRIPTOR = null_mut();
        let mut current_acl: *mut ACL = null_mut();
        check(GetNamedSecurityInfoW(
            target.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut current_acl,
            null_mut(),
            &mut current,
        ))?;
        let mut descriptor: PSECURITY_DESCRIPTOR = null_mut();
        let text = wide(OsStr::new(&sddl));
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            let error = io::Error::last_os_error();
            LocalFree(current as HLOCAL);
            return Err(error);
        }
        let (mut present, mut defaulted) = (0, 0);
        let mut private: *mut ACL = null_mut();
        GetSecurityDescriptorDacl(descriptor, &mut present, &mut private, &mut defaulted);

        let mut all = entries(private, |_| true);
        all.extend(entries(current_acl, |header| {
            header.AceFlags as u32 & INHERITED_ACE == 0
        }));
        let size = size_of::<ACL>() as u32 + all.iter().map(|(_, size)| size).sum::<u32>();
        let mut merged = vec![0u64; (size as usize).div_ceil(8)];
        let acl = merged.as_mut_ptr() as *mut ACL;
        let mut result = if InitializeAcl(acl, merged.len() as u32 * 8, ACL_REVISION) == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        };
        for (entry, size) in all {
            if result.is_ok() && AddAce(acl, ACL_REVISION, u32::MAX, entry, size) == 0 {
                result = Err(io::Error::last_os_error());
            }
        }
        let result = result.and_then(|()| {
            check(SetNamedSecurityInfoW(
                target.as_ptr() as *mut u16,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                acl,
                null(),
            ))
        });
        LocalFree(descriptor as HLOCAL);
        LocalFree(current as HLOCAL);
        result
    }
}

pub(crate) fn local_time() -> LocalTime {
    // SAFETY: both structures are plain data filled by the calls.
    unsafe {
        let mut time: SYSTEMTIME = std::mem::zeroed();
        GetLocalTime(&mut time);
        let mut zone: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let id = GetTimeZoneInformation(&mut zone);
        let bias = zone.Bias
            + match id {
                TIME_ZONE_ID_STANDARD => zone.StandardBias,
                TIME_ZONE_ID_DAYLIGHT => zone.DaylightBias,
                _ => 0,
            };
        LocalTime {
            year: time.wYear as i32,
            month: time.wMonth as u32,
            day: time.wDay as u32,
            hour: time.wHour as u32,
            minute: time.wMinute as u32,
            second: time.wSecond as u32,
            offset_seconds: -bias * 60,
        }
    }
}

pub(crate) fn physical_memory() -> Option<u64> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: a zeroed structure whose size field is set, filled by the call.
    unsafe {
        let mut status: MEMORYSTATUSEX = std::mem::zeroed();
        status.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        (GlobalMemoryStatusEx(&mut status) != 0 && status.ullTotalPhys > 0)
            .then_some(status.ullTotalPhys)
    }
}

/// The update sequence number NTFS last gave `path` (`FSCTL_READ_FILE_USN_DATA`), a link
/// read as itself: it changes at every write of a file, where its timestamp may not (one
/// clock tick, about 15 ms, holds several writes). `None` on a volume without a change
/// journal (FAT, a network share) or a path that cannot be opened.
pub fn change_number(path: &Path) -> Option<i64> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    const FSCTL_READ_FILE_USN_DATA: u32 = 0x0009_00EB;
    let name = wide(path.as_os_str());
    // SAFETY: `name` is NUL-terminated; the handle is owned and closed on drop; the
    // buffer outlives the call that fills it, and only bytes it wrote are read.
    unsafe {
        let handle = CreateFileW(
            name.as_ptr(),
            // No access right: attributes only, as `lstat`; a folder opens too.
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        );
        if handle.is_null() || handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
            return None;
        }
        let handle = OwnedHandle::from_raw_handle(handle);
        let mut record = [0u64; 128];
        let mut written = 0u32;
        let read = DeviceIoControl(
            std::os::windows::io::AsRawHandle::as_raw_handle(&handle),
            FSCTL_READ_FILE_USN_DATA,
            null(),
            0,
            record.as_mut_ptr().cast(),
            size_of::<[u64; 128]>() as u32,
            &mut written,
            null_mut(),
        );
        if read == 0 || written < 48 {
            return None;
        }
        let bytes: &[u8] = std::slice::from_raw_parts(record.as_ptr().cast(), written as usize);
        let at = match u16::from_le_bytes([bytes[4], bytes[5]]) {
            // USN_RECORD_V2: the file reference numbers are 8 bytes each.
            2 => 24,
            // USN_RECORD_V3: 16 bytes each.
            3 if written >= 48 => 40,
            _ => return None,
        };
        let usn = i64::from_le_bytes(bytes[at..at + 8].try_into().ok()?);
        // Zero: the volume keeps no change journal, nothing to compare.
        (usn != 0).then_some(usn)
    }
}
