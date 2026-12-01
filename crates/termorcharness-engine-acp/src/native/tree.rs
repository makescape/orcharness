//! A native agent's whole process tree, so that stopping it stops what its own tools
//! started: its own process group on Unix, a Job Object that kills on close on Windows.
use std::process::{Child, Command};

/// Before the agent starts: its own group (Unix), no console window (Windows).
pub fn prepare(command: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        std::os::windows::process::CommandExt::creation_flags(command, CREATE_NO_WINDOW);
    }
}

/// The tree of a started agent. Killed on [`Tree::kill`] or when dropped.
pub struct Tree {
    #[cfg(unix)]
    group: Option<i32>,
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl Tree {
    /// Takes the agent's tree in hand right after it started. On Windows a process the
    /// agent starts before it is assigned to the job escapes it: it has not answered
    /// `initialize` yet, so no tool of its own runs then.
    pub fn adopt(child: &Child) -> std::io::Result<Self> {
        #[cfg(unix)]
        {
            Ok(Self {
                group: i32::try_from(child.id()).ok(),
            })
        }
        #[cfg(windows)]
        {
            let job = job::Job::new()?;
            job.assign(child)?;
            Ok(Self { job: Some(job) })
        }
    }

    /// Kills every process of the tree; once only.
    pub fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(group) = self.group.take() {
            // SAFETY: a plain signal to the group the agent leads (`process_group(0)`).
            unsafe {
                libc::killpg(group, libc::SIGKILL);
            }
        }
        #[cfg(windows)]
        if let Some(job) = self.job.take() {
            job.terminate();
        }
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(windows)]
mod job {
    use std::ffi::c_void;
    use std::mem::{size_of, zeroed};
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::ptr::null;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    /// An anonymous job whose processes die when its last handle closes.
    pub struct Job(HANDLE);

    // SAFETY: the handle is owned by this value alone and used through thread-safe calls.
    unsafe impl Send for Job {}

    impl Job {
        pub fn new() -> std::io::Result<Self> {
            // SAFETY: an anonymous job with default security.
            let handle = unsafe { CreateJobObjectW(null(), null()) };
            if handle.is_null() {
                return Err(std::io::Error::last_os_error());
            }
            let job = Self(handle);
            // SAFETY: a zeroed limit structure is valid; only the flag is set.
            let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: the pointer and size describe `limits`, alive for the call.
            let set = unsafe {
                SetInformationJobObject(
                    job.0,
                    JobObjectExtendedLimitInformation,
                    (&raw const limits).cast::<c_void>(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if set == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(job)
        }

        pub fn assign(&self, child: &Child) -> std::io::Result<()> {
            // SAFETY: the child's handle stays open while `child` lives.
            let assigned = unsafe { AssignProcessToJobObject(self.0, child.as_raw_handle()) };
            if assigned == 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        }

        /// Kills every process of the job now; closing the handle afterwards would too.
        pub fn terminate(self) {
            // SAFETY: the job handle is valid until `drop` closes it.
            unsafe {
                TerminateJobObject(self.0, 1);
            }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: closed once, here; kill-on-close ends what remains.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}
