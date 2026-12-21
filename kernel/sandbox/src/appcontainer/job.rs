//! Creating the child in a job that dies with the launcher.

use crate::appcontainer::acl::{wide, LocalSid};
use crate::appcontainer::launch::Launch;
use crate::appcontainer::profile::{
    container_sid, create_temporary_folder, ProfileLock, GROUP_ENABLED,
};
use std::ffi::{c_void, OsStr, OsString};
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{FreeSid, SECURITY_CAPABILITIES, SID_AND_ATTRIBUTES};
use windows_sys::Win32::System::Console::{
    GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, InitializeProcThreadAttributeList, OpenProcess,
    UpdateProcThreadAttribute, WaitForMultipleObjects, CREATE_NO_WINDOW,
    EXTENDED_STARTUPINFO_PRESENT, INFINITE, LPPROC_THREAD_ATTRIBUTE_LIST, PROCESS_INFORMATION,
    PROCESS_SYNCHRONIZE, PROC_THREAD_ATTRIBUTE_JOB_LIST,
    PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES, STARTUPINFOEXW,
};

/// One argument of a command line, as `CommandLineToArgvW` reads it back.
fn quote(argument: &OsStr, line: &mut Vec<u16>) {
    let units: Vec<u16> = argument.encode_wide().collect();
    let space = |u: &u16| *u == b' ' as u16 || *u == b'\t' as u16;
    if !units.is_empty() && !units.iter().any(|u| space(u) || *u == b'"' as u16) {
        line.extend(units);
        return;
    }
    line.push(b'"' as u16);
    let mut backslashes = 0;
    for unit in units {
        if unit == b'\\' as u16 {
            backslashes += 1;
        } else {
            if unit == b'"' as u16 {
                line.extend(std::iter::repeat_n(b'\\' as u16, backslashes + 1));
            }
            backslashes = 0;
        }
        line.push(unit);
    }
    line.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
    line.push(b'"' as u16);
}

fn command_line(arguments: &[OsString]) -> Vec<u16> {
    let mut line = Vec::new();
    for (index, argument) in arguments.iter().enumerate() {
        if index > 0 {
            line.push(b' ' as u16);
        }
        quote(argument, &mut line);
    }
    line.push(0);
    line
}

pub(crate) fn spawn_and_wait(launch: &Launch) -> io::Result<u32> {
    if let Some(name) = &launch.container {
        create_temporary_folder(name);
    }
    let capabilities = launch
        .capabilities
        .iter()
        .map(|sid| LocalSid::parse(sid))
        .collect::<io::Result<Vec<_>>>()?;
    let mut attributes: Vec<SID_AND_ATTRIBUTES> = capabilities
        .iter()
        .map(|sid| SID_AND_ATTRIBUTES {
            Sid: sid.0,
            Attributes: GROUP_ENABLED,
        })
        .collect();
    // SAFETY: every pointer given to the system outlives the CreateProcessW
    // call below: `attributes`, `capabilities`, `container_sid`, `list_buffer`,
    // `line`. Handles are closed by the process exit, which is the point.
    unsafe {
        let profiles = launch
            .container
            .as_ref()
            .map(|_| ProfileLock::take())
            .transpose()?;
        let container_sid = match &launch.container {
            Some(name) => container_sid(name)?,
            None => null_mut(),
        };
        let mut security = SECURITY_CAPABILITIES {
            AppContainerSid: container_sid,
            Capabilities: attributes.as_mut_ptr(),
            CapabilityCount: attributes.len() as u32,
            Reserved: 0,
        };
        let mut size = 0usize;
        let count = 1 + u32::from(launch.container.is_some());
        InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
        let mut list_buffer = vec![0u64; size.div_ceil(8)];
        let list = list_buffer.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
        if InitializeProcThreadAttributeList(list, count, 0, &mut size) == 0 {
            return Err(io::Error::last_os_error());
        }
        if launch.container.is_some()
            && UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                &mut security as *mut _ as *mut c_void,
                size_of::<SECURITY_CAPABILITIES>(),
                null_mut(),
                null(),
            ) == 0
        {
            return Err(io::Error::last_os_error());
        }

        let job_name = launch.job_name.as_deref().map(wide);
        let job = CreateJobObjectW(null(), job_name.as_ref().map_or(null(), |n| n.as_ptr()));
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // A job of that name already there is someone else's: its caps are not ours.
        if job_name.is_some() && GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(job);
            return Err(io::Error::other("a job of that name already exists"));
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // The whole tree's committed memory: beyond, its allocations fail.
        if let Some(memory) = launch.job_memory {
            limits.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_JOB_MEMORY;
            limits.JobMemoryLimit = memory;
        }
        if SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &limits as *const _ as *const c_void,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }

        // Create the child already in the kill-on-close job. A launcher that
        // dies during CreateProcess must never leave a suspended orphan.
        if UpdateProcThreadAttribute(
            list,
            0,
            PROC_THREAD_ATTRIBUTE_JOB_LIST as usize,
            std::ptr::from_ref(&job).cast(),
            size_of::<HANDLE>(),
            null_mut(),
            null(),
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let parent: HANDLE = OpenProcess(PROCESS_SYNCHRONIZE, 0, launch.parent);
        if parent.is_null() {
            return Err(io::Error::last_os_error());
        }

        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = list;
        // Explicit: with CREATE_NO_WINDOW the child would not get them otherwise.
        startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup.StartupInfo.hStdInput = GetStdHandle(STD_INPUT_HANDLE);
        startup.StartupInfo.hStdOutput = GetStdHandle(STD_OUTPUT_HANDLE);
        startup.StartupInfo.hStdError = GetStdHandle(STD_ERROR_HANDLE);
        let mut process: PROCESS_INFORMATION = zeroed();
        let mut line = command_line(&launch.program);
        let application = wide(&launch.program[0]);
        if CreateProcessW(
            application.as_ptr(),
            line.as_mut_ptr(),
            null(),
            null(),
            1,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW,
            null(),
            null(),
            &startup.StartupInfo,
            &mut process,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        drop(profiles);
        CloseHandle(process.hThread);

        let handles = [process.hProcess, parent];
        let woken = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
        if woken != WAIT_OBJECT_0 {
            // The parent is gone: leaving closes the job.
            return Ok(125);
        }
        let mut code = 0u32;
        if GetExitCodeProcess(process.hProcess, &mut code) == 0 {
            return Err(io::Error::last_os_error());
        }
        if !container_sid.is_null() {
            FreeSid(container_sid);
        }
        Ok(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_survive_the_command_line() {
        let line = command_line(&[
            OsString::from(r"C:\Program Files\python.exe"),
            OsString::from("-c"),
            OsString::from(r#"print("a b\")"#),
            OsString::from(""),
            OsString::from(r"C:\dir with space\"),
        ]);
        let text = String::from_utf16_lossy(&line[..line.len() - 1]);
        assert_eq!(
            text,
            r#""C:\Program Files\python.exe" -c "print(\"a b\\\")" "" "C:\dir with space\\""#
        );
    }
}
