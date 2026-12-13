//! Resource caps of a launch's job (DEV-ESC-87), and what the caller reads of it.
//!
//! The caller names the job and its memory cap through two variables of the
//! launcher, which the launcher takes out of the environment its child gets.
//! The job is created by the launcher; the caller opens it by name to read the
//! CPU time and the peak memory of the whole tree, dead processes included.

use crate::appcontainer::acl::wide_str;
use std::ffi::c_void;
use std::io;
use std::mem::{size_of, zeroed};
use std::process::Command;
use std::time::Duration;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation, OpenJobObjectW,
    QueryInformationJobObject, TerminateJobObject, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
};

/// Name of the job, in the session's namespace (`Local\…`).
pub(crate) const JOB_NAME_ENV: &str = "ORCHARNESS_KERNEL_LAUNCH_JOB_NAME";
/// Bytes of memory the whole tree may commit; allocations beyond fail.
pub(crate) const JOB_MEMORY_ENV: &str = "ORCHARNESS_KERNEL_LAUNCH_JOB_MEMORY";

/// `JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE` (`Win32_System_SystemServices`).
const ACCESS: u32 = 0x0004 | 0x0008;

/// Asks the launcher of `command` (built by [`crate::command`] or
/// [`crate::unconfined_command`]) for a job named `name`, capped at `memory`
/// bytes when given.
pub fn limit_job(command: &mut Command, name: &str, memory: Option<u64>) {
    command.env(JOB_NAME_ENV, format!("Local\\{name}"));
    if let Some(memory) = memory {
        command.env(JOB_MEMORY_ENV, memory.to_string());
    }
}

/// The job of a running launch, opened by the caller.
pub struct JobUsage(HANDLE);

// SAFETY: a job handle may be used from any thread.
unsafe impl Send for JobUsage {}

impl JobUsage {
    /// Opens the launcher's job by the same name passed to [`limit_job`].
    pub fn open(name: &str) -> io::Result<Self> {
        let name = wide_str(&format!("Local\\{name}"));
        // SAFETY: a valid, nul-terminated name.
        let handle = unsafe { OpenJobObjectW(ACCESS, 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    /// User and kernel time of every process the job ever held.
    pub fn cpu(&self) -> Option<Duration> {
        // SAFETY: plain data filled by the call.
        let info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
            unsafe { self.query(JobObjectBasicAccountingInformation)? };
        let ticks = info.TotalUserTime.max(0) as u64 + info.TotalKernelTime.max(0) as u64;
        Some(Duration::from_nanos(ticks.saturating_mul(100)))
    }

    /// The most memory the job ever committed at once.
    pub fn peak_memory(&self) -> Option<u64> {
        // SAFETY: plain data filled by the call.
        let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
            unsafe { self.query(JobObjectExtendedLimitInformation)? };
        Some(info.PeakJobMemoryUsed as u64)
    }

    /// Kills every process of the job at once.
    pub fn terminate(&self) {
        // SAFETY: a handle opened with JOB_OBJECT_TERMINATE.
        unsafe { TerminateJobObject(self.0, 137) };
    }

    /// SAFETY: `T` must be the plain structure of `class`.
    unsafe fn query<T>(&self, class: i32) -> Option<T> {
        let mut info: T = zeroed();
        let ok = QueryInformationJobObject(
            self.0,
            class,
            &mut info as *mut T as *mut c_void,
            size_of::<T>() as u32,
            std::ptr::null_mut(),
        );
        (ok != 0).then_some(info)
    }
}

impl Drop for JobUsage {
    fn drop(&mut self) {
        // SAFETY: a handle this value owns.
        unsafe { CloseHandle(self.0) };
    }
}
