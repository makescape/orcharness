//! The standard streams of a process that speaks a protocol on them.
use std::fs::File;
use std::io;

/// Takes stdin and stdout away from the process and hands them to the caller alone.
/// From then on the process's stdin reads nothing and its stdout goes to stderr: a
/// child that inherits them, or a stray `println!`, can neither consume a request nor
/// write between two answers. Call it before any thread or child is started.
pub fn take() -> io::Result<(File, File)> {
    #[cfg(unix)]
    {
        use std::os::fd::{AsFd, AsRawFd};
        // Duplicates are close-on-exec: no child gets the protocol's ends.
        let input = File::from(io::stdin().as_fd().try_clone_to_owned()?);
        let output = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        let null = File::open("/dev/null")?;
        // SAFETY: three descriptors open in this process; `dup2` closes its target first.
        let replaced = unsafe {
            libc::dup2(null.as_raw_fd(), libc::STDIN_FILENO) >= 0
                && libc::dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO) >= 0
        };
        if !replaced {
            return Err(io::Error::last_os_error());
        }
        Ok((input, output))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{AsHandle, AsRawHandle, IntoRawHandle};
        use windows_sys::Win32::Foundation::{SetHandleInformation, HANDLE_FLAG_INHERIT};
        use windows_sys::Win32::System::Console::{
            SetStdHandle, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        };
        let (stdin, stdout) = (io::stdin(), io::stdout());
        // Duplicates are not inheritable: no child gets the protocol's ends.
        let input = File::from(stdin.as_handle().try_clone_to_owned()?);
        let output = File::from(stdout.as_handle().try_clone_to_owned()?);
        // Kept open for the life of the process, as the standard input it becomes.
        let null = File::open("NUL")?.into_raw_handle();
        let errors = io::stderr().as_raw_handle();
        // SAFETY: handles of this process, valid or null; a null one is refused by the
        // system and reported, never dereferenced.
        unsafe {
            // The originals stay open under their duplicates: closed to children too.
            SetHandleInformation(stdin.as_raw_handle(), HANDLE_FLAG_INHERIT, 0);
            SetHandleInformation(stdout.as_raw_handle(), HANDLE_FLAG_INHERIT, 0);
            if SetStdHandle(STD_INPUT_HANDLE, null) == 0
                || SetStdHandle(STD_OUTPUT_HANDLE, errors) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((input, output))
    }
}
