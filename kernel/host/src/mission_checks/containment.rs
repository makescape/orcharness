//! A private mount and process namespace inside a bounded cgroup.

use orcharness_kernel_core::harness::MissionCheckDefinition;
use orcharness_kernel_sandbox::{mission_scope::MissionScope, Services};
use std::fs::{self, File, OpenOptions};
use std::io::{self, PipeReader, Read, Seek, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const STOP_WAIT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(5);
const TIMEOUT: &str = "/usr/bin/timeout";

pub(super) fn trusted_bwrap() -> io::Result<&'static Path> {
    let path = Path::new("/usr/bin/bwrap");
    trusted_program(path)?;
    Ok(path)
}

fn trusted_program(path: &Path) -> io::Result<()> {
    for entry in path.ancestors() {
        let metadata = fs::symlink_metadata(entry)?;
        let expected_type = if entry == path {
            metadata.is_file()
        } else {
            metadata.is_dir()
        };
        if !expected_type || metadata.uid() != 0 || metadata.mode() & 0o6022 != 0 {
            return Err(io::Error::other(
                "mission check launcher is not a trusted unprivileged program",
            ));
        }
    }
    Ok(())
}

pub(super) fn offline_command(
    bwrap: &Path,
    definition: &MissionCheckDefinition,
    deadline: Instant,
) -> io::Result<(Command, File)> {
    let watchdog = fs::canonicalize(TIMEOUT)?;
    trusted_program(&watchdog)?;
    let remaining = time_left(deadline)?;
    let watchdog_time = format!("{}.{:09}s", remaining.as_secs(), remaining.subsec_nanos());
    let filter = seccomp(Services::None)?;
    // The timer is outside the check's PID namespace. It kills bubblewrap
    // even if the host is stalled, and bubblewrap's PID namespace dies with it.
    let mut command = Command::new(watchdog);
    command
        .args(["--foreground", "--signal=KILL", &watchdog_time])
        .arg(bwrap)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .args([
            "--unshare-user",
            "--unshare-pid",
            "--unshare-cgroup",
            "--unshare-uts",
            "--unshare-ipc",
            "--unshare-net",
            "--disable-userns",
            "--assert-userns-disabled",
            "--cap-drop",
            "ALL",
            "--new-session",
            "--die-with-parent",
            "--clearenv",
            "--ro-bind",
            "/usr/bin",
            "/usr/bin",
            "--symlink",
            "usr/bin",
            "/bin",
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--symlink",
            "usr/lib",
            "/lib",
            "--ro-bind-try",
            "/usr/lib64",
            "/usr/lib64",
            "--symlink",
            "usr/lib64",
            "/lib64",
            "--dev",
            "/dev",
            "--size",
        ])
        .arg(definition.memory_bytes.to_string())
        .args([
            "--tmpfs",
            "/scratch",
            "--dir",
            "/scratch/home",
            "--dir",
            "/scratch/tmp",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/scratch/home",
            "--setenv",
            "TMPDIR",
            "/scratch/tmp",
            "--setenv",
            "LANG",
            "C",
            "--seccomp",
        ])
        .arg(filter.as_raw_fd().to_string());
    Ok((command, filter))
}

pub(super) fn run_scoped(
    mut command: Command,
    filter: &File,
    delegated_cgroup: &Path,
    definition: &MissionCheckDefinition,
    deadline: Instant,
    file_limit: Option<u64>,
    mut output: Option<&mut Output>,
) -> io::Result<(ExitStatus, String)> {
    time_left(deadline)?;
    let mut random = [0_u8; 24];
    getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
    let name = format!(
        "mission-{}",
        random
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    );
    let scope = MissionScope::create(delegated_cgroup, &name)?;
    let dir = delegated_cgroup.join(&name);
    let mut child = None;
    let result = (|| {
        install_limits(&dir, definition)?;
        let entry = OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("cgroup.procs"))?;
        enter_before_exec(&mut command, entry, filter.as_raw_fd(), file_limit);
        time_left(deadline)?;
        let process = child.insert(command.spawn()?);
        let status = wait(process, deadline, output.as_deref_mut())?;
        let memory_events = fs::read_to_string(dir.join("memory.events"))?;
        for line in memory_events.lines() {
            if let Some(count) = line.strip_prefix("oom ") {
                if count != "0" {
                    return Err(io::Error::other("mission check exhausted its memory limit"));
                }
                return Ok(status);
            }
        }
        Err(io::Error::other("cannot read mission check memory events"))
    })();

    // Both successful and failed launch paths must seal the exact domain.
    let sealed = scope.seal_and_stop(STOP_WAIT);
    if let Some(mut child) = child {
        if sealed.is_ok() {
            child.wait()?;
        } else {
            // The namespace still dies with its launcher, but this is
            // insufficient evidence to issue a receipt.
            let _ = child.kill();
            let _ = wait(&mut child, Instant::now() + STOP_WAIT, None);
        }
    }
    let scope_id = sealed?;
    let status = result?;
    if let Some(output) = output {
        output.drain()?;
    }
    Ok((
        status,
        format!("sealed:{name}:{}:{}", scope_id.device, scope_id.inode),
    ))
}

fn install_limits(dir: &Path, definition: &MissionCheckDefinition) -> io::Result<()> {
    for (name, maximum) in [
        ("memory.max", definition.memory_bytes),
        ("memory.swap.max", 0),
        ("memory.oom.group", 1),
        ("pids.max", u64::from(definition.max_processes)),
    ] {
        let file = dir.join(name);
        fs::write(&file, maximum.to_string())?;
        let applied = fs::read_to_string(&file)?.trim().parse::<u64>().ok();
        if applied.is_none_or(|value| value > maximum || (maximum != 0 && value == 0)) {
            return Err(io::Error::other(format!(
                "mission check limit {name} was not enforced"
            )));
        }
    }
    Ok(())
}

fn enter_before_exec(command: &mut Command, entry: File, filter: RawFd, file_limit: Option<u64>) {
    // SAFETY: getpid has no arguments.
    let parent = unsafe { libc::getpid() };
    // SAFETY: the callback performs only direct async-signal-safe syscalls.
    // The cgroup descriptor is owned by the closure and the filter stays open
    // in the parent until all calls to spawn return. Write "0" to join the
    // exact cgroup before any executable code can run in the child.
    unsafe {
        command.pre_exec(move || {
            if libc::write(entry.as_raw_fd(), b"0".as_ptr().cast(), 1) != 1
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0) != 0
                || libc::syscall(
                    libc::SYS_close_range,
                    3_u32,
                    u32::MAX,
                    libc::CLOSE_RANGE_CLOEXEC,
                ) != 0
                || libc::fcntl(filter, libc::F_SETFD, 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != parent {
                return Err(io::Error::from_raw_os_error(libc::ECHILD));
            }
            if let Some(maximum) = file_limit {
                let limit = libc::rlimit {
                    rlim_cur: maximum,
                    rlim_max: maximum,
                };
                if libc::setrlimit(libc::RLIMIT_FSIZE, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
}

pub(super) fn time_left(deadline: Instant) -> io::Result<Duration> {
    deadline
        .checked_duration_since(Instant::now())
        .ok_or_else(|| io::Error::new(io::ErrorKind::TimedOut, "mission check timed out"))
}

fn wait(
    child: &mut Child,
    deadline: Instant,
    mut output: Option<&mut Output>,
) -> io::Result<ExitStatus> {
    loop {
        time_left(deadline)?;
        if let Some(output) = output.as_deref_mut() {
            output.drain()?;
        }
        if let Some(status) = child.try_wait()? {
            if let Some(output) = output.as_deref_mut() {
                output.drain()?;
            }
            return Ok(status);
        }
        std::thread::sleep(POLL.min(time_left(deadline)?));
    }
}

pub(super) struct Output {
    reader: PipeReader,
    first: Option<u8>,
    remaining: u64,
}

impl Output {
    pub(super) fn new(reader: PipeReader, ceiling: u64) -> io::Result<Self> {
        // SAFETY: the pipe descriptor is held by the reader. Its write end
        // remains blocking and independent of these status flags.
        if unsafe { libc::fcntl(reader.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            reader,
            first: None,
            remaining: ceiling + 1,
        })
    }

    pub(super) fn first(&self) -> Option<u8> {
        self.first
    }

    fn drain(&mut self) -> io::Result<()> {
        let mut buffer = [0_u8; 4096];
        loop {
            let capacity = buffer.len().min(self.remaining as usize + 1);
            match self.reader.read(&mut buffer[..capacity]) {
                Ok(0) => return Ok(()),
                Ok(count) => {
                    self.first.get_or_insert(buffer[0]);
                    self.remaining = self.remaining.checked_sub(count as u64).ok_or_else(|| {
                        io::Error::other("mission check exceeded its combined output limit")
                    })?;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(error) => return Err(error),
            }
        }
    }
}

fn seccomp(services: Services) -> io::Result<File> {
    if services != Services::None {
        return Err(io::Error::other("mission check sandbox allows no services"));
    }
    // seccomp_data's native syscall number and audit architecture fields.
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    let native_arch = match std::env::consts::ARCH {
        "x86_64" => 0xc000_003e,
        "aarch64" => 0xc000_00b7,
        _ => {
            return Err(io::Error::other(
                "mission check seccomp architecture is unsupported",
            ))
        }
    };
    const LOAD: u16 = (libc::BPF_LD | libc::BPF_W | libc::BPF_ABS) as u16;
    const EQ: u16 = (libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K) as u16;
    const GE: u16 = (libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K) as u16;
    const RET: u16 = (libc::BPF_RET | libc::BPF_K) as u16;
    const KILL: u32 = libc::SECCOMP_RET_KILL_PROCESS;
    let mut filter = vec![
        (LOAD, 0, 0, ARCH),
        (EQ, 1, 0, native_arch),
        (RET, 0, 0, KILL),
        (LOAD, 0, 0, NR),
    ];
    if std::env::consts::ARCH == "x86_64" {
        // Refuse the x32 ABI, which shares the x86-64 audit architecture.
        filter.extend([(GE, 0, 1, 1 << 30), (RET, 0, 0, KILL)]);
    }
    for syscall in [
        libc::SYS_socket,
        libc::SYS_socketpair,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_io_uring_setup,
        libc::SYS_io_uring_enter,
        libc::SYS_io_uring_register,
    ] {
        filter.extend([
            (EQ, 0, 1, syscall as u32),
            (RET, 0, 0, libc::SECCOMP_RET_ERRNO | libc::EPERM as u32),
        ]);
    }
    filter.push((RET, 0, 0, libc::SECCOMP_RET_ALLOW));
    // SAFETY: the fixed name is NUL-terminated. On success we own the fd.
    let fd = unsafe { libc::memfd_create(c"mission-check-seccomp".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut file = unsafe { File::from_raw_fd(fd) };
    // Native struct sock_filter representation: u16 code, u8 jt, u8 jf, u32 k.
    for (code, yes, no, argument) in filter {
        file.write_all(&code.to_ne_bytes())?;
        file.write_all(&[yes, no])?;
        file.write_all(&argument.to_ne_bytes())?;
    }
    file.rewind()?;
    Ok(file)
}
