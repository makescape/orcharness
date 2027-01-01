//! The PATH of the user's login shell, as T3 Code reads it (`packages/shared/src/shell.ts`):
//! an app started from the Finder or the Explorer does not inherit it, so a CLI
//! installed by a version manager or by npm would not be found.
//!
//! macOS and Linux: `<shell> -ilc` prints PATH between two markers, from `$SHELL`,
//! then the shell of the account, then `/bin/zsh` (macOS) or `/bin/bash`; on macOS
//! `launchctl getenv PATH` is the last resort. Windows: `pwsh.exe`, then
//! `powershell.exe`, read the user's PATH. Each try is bounded, and the answer is
//! kept for the life of the process until [`refresh_login_path`].
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const START: &str = "__ORCHARNESS_KERNEL_ENV_PATH_START__";
const END: &str = "__ORCHARNESS_KERNEL_ENV_PATH_END__";
const SHELL_TIMEOUT: Duration = Duration::from_secs(5);
/// Set to `1`, no login shell is started to read the PATH or the environment: the
/// inherited ones stand. For a bench run or a probe that must not run the user's
/// profile (which may call anything with the user's credentials).
pub const NO_LOGIN_SHELL: &str = "ORCHARNESS_KERNEL_NO_LOGIN_SHELL";

/// Whether [`NO_LOGIN_SHELL`]'s value lets a login shell start.
#[cfg(any(not(windows), test))]
fn login_shell_allowed(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("1"))
}
#[cfg(target_os = "macos")]
const LAUNCHCTL_TIMEOUT: Duration = Duration::from_secs(2);

/// The value printed between the markers, if the shell got that far. A profile
/// may print anything before or after: only what lies between counts.
pub fn between_markers(output: &str) -> Option<String> {
    let start = output.find(START)? + START.len();
    let rest = &output[start..];
    let end = rest.find(END)?;
    let value = rest[..end].trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// The shell's entries first, then the inherited ones it lacks; no duplicate, no empty entry.
pub fn merge_paths(shell: Option<&OsStr>, inherited: Option<&OsStr>) -> OsString {
    let mut seen: Vec<PathBuf> = Vec::new();
    for value in [shell, inherited].into_iter().flatten() {
        for entry in std::env::split_paths(value) {
            if !entry.as_os_str().is_empty() && !seen.contains(&entry) {
                seen.push(entry);
            }
        }
    }
    std::env::join_paths(seen).unwrap_or_default()
}

/// `path` without its entries inside `temporary`, the system's temporary directory.
/// A terminal or a tool may put per-session wrappers first there (cmux writes
/// `$TMPDIR/cmux-cli-shims/<id>/codex`): such a file is not a program installed on
/// the machine, it would be run in place of the user's CLI and it vanishes with its
/// session. Entries are compared as written and resolved (`/var` is `/private/var`
/// on macOS); a `temporary` with no parent (a root) removes nothing.
pub fn without_temporary(path: &OsStr, temporary: &Path) -> OsString {
    if temporary.parent().is_none() {
        return path.to_owned();
    }
    let resolved = temporary.canonicalize().ok();
    let inside = |entry: &Path| {
        entry.starts_with(temporary)
            || resolved.as_deref().is_some_and(|resolved| {
                entry.starts_with(resolved)
                    || entry
                        .canonicalize()
                        .is_ok_and(|entry| entry.starts_with(resolved))
            })
    };
    std::env::join_paths(std::env::split_paths(path).filter(|entry| !inside(entry)))
        .unwrap_or_else(|_| path.to_owned())
}

/// Capture and child exit share one deadline, including time spent launching.
/// EOF may depend on a profile's descendants, not just on its main shell.
#[cfg(unix)]
pub(crate) fn output_within(mut command: Command, timeout: Duration) -> Option<String> {
    use std::os::unix::process::CommandExt;
    let deadline = Instant::now().checked_add(timeout)?;
    // Allocate the reaper before launching: thread-allocation failure must not
    // leave a child behind. It never owns stdout and is never joined by callers.
    let (reap, receiver) = std::sync::mpsc::channel::<std::process::Child>();
    let _reaper = std::thread::Builder::new()
        .name("login-path-reap".into())
        .spawn(move || {
            let Ok(mut child) = receiver.recv() else {
                return;
            };
            if let Err(error) = child.wait() {
                eprintln!("login PATH: cannot reap probe child: {error}");
            }
        })
        .ok()?;
    if Instant::now() >= deadline {
        return None;
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // A session of its own, not only a group: an interactive shell that still has
    // a controlling terminal makes itself its foreground group, and whatever was
    // reading that terminal (the CLI or dev server this app was started from) is
    // then stopped by SIGTTIN. Its PID is its PGID all the same, for `stop_probe`.
    // SAFETY: setsid is async-signal-safe and touches no memory of the parent.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() < 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    let output = capture_until(&mut child, deadline);
    if output.is_none() {
        stop_probe(child, reap);
    }
    output
}

#[cfg(unix)]
fn capture_until(child: &mut std::process::Child, deadline: Instant) -> Option<String> {
    use std::os::fd::AsRawFd;
    let mut stdout = child.stdout.take()?;
    let fd = stdout.as_raw_fd();
    // SAFETY: stdout owns this live pipe. Nonblocking reads let this same thread
    // close it at the deadline, even if an escaped descendant never closes its end.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return None;
    }
    let (mut exited, mut eof) = (false, false);
    let mut bytes = Vec::new();
    let mut buffer = [0; 8192];
    while Instant::now() < deadline {
        if !exited {
            match probe_exited(child.id()) {
                Ok(done) => exited = done,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => return None,
            }
        }
        if !eof {
            match stdout.read(&mut buffer) {
                Ok(0) => eof = true,
                Ok(count) => {
                    bytes.extend_from_slice(&buffer[..count]);
                    continue; // Check the deadline even under continuous output.
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Err(_) => return None,
            }
        }
        if exited && eof {
            let output = String::from_utf8(bytes).ok()?;
            child.try_wait().ok()??;
            return Some(output);
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20)),
        );
    }
    None // stdout is dropped here; there is no capture thread or blocking join.
}

#[cfg(unix)]
fn probe_exited(pid: u32) -> std::io::Result<bool> {
    // Keep the exited leader waitable until capture completes: its reserved PID
    // prevents signaling an unrelated, reused process group on capture timeout.
    // SAFETY: zero initializes the no-event sentinel; waitid writes valid siginfo.
    let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
    let result = unsafe {
        libc::waitid(
            libc::P_PID,
            pid,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        )
    };
    if result < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: WEXITED reports SIGCHLD information; si_pid is also zero on no event.
    Ok(unsafe { info.si_pid() } == pid as i32)
}

#[cfg(unix)]
fn stop_probe(mut child: std::process::Child, reap: std::sync::mpsc::Sender<std::process::Child>) {
    // Kill the group before reaping its leader, so its PGID cannot be reused.
    // SAFETY: the child leads a new session, so its own PID is also its PGID.
    if unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) } < 0 {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::ESRCH) {
            eprintln!("login PATH: cannot kill probe group: {error}");
        }
    }
    match child.try_wait() {
        Ok(Some(_)) => return,
        Ok(None) => {}
        Err(error) => eprintln!("login PATH: cannot poll probe child: {error}"),
    }
    if let Err(error) = child.kill() {
        // InvalidInput means the child has already exited.
        if error.kind() != std::io::ErrorKind::InvalidInput {
            eprintln!("login PATH: cannot kill probe child: {error}");
        }
    }
    // The waiting reaper owns only the direct child, not LOGIN_PATH or its pipe.
    // It cannot close its receiver before a send while this sender is live.
    if let Err(mut error) = reap.send(child) {
        eprintln!("login PATH: probe reaper disconnected");
        if let Err(error) = error.0.try_wait() {
            eprintln!("login PATH: cannot recover probe wait status: {error}");
        }
    }
}

/// Its stdout once it exits, `None` past `timeout`: the child (and on Unix its
/// whole process group, a profile may start others) is then killed.
#[cfg(not(unix))]
fn output_within(mut command: Command, timeout: Duration) -> Option<String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    reader.join().ok()
}

#[cfg(unix)]
fn account_shell() -> Option<PathBuf> {
    // SAFETY: getpwuid returns a pointer to static storage or null; read at once.
    unsafe {
        let entry = libc::getpwuid(libc::getuid());
        if entry.is_null() || (*entry).pw_shell.is_null() {
            return None;
        }
        let shell = std::ffi::CStr::from_ptr((*entry).pw_shell);
        let shell = std::str::from_utf8(shell.to_bytes()).ok()?;
        (!shell.is_empty()).then(|| PathBuf::from(shell))
    }
}

#[cfg(unix)]
fn shell_candidates() -> Vec<PathBuf> {
    let fallback = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/bash"
    };
    let mut shells: Vec<PathBuf> = Vec::new();
    let found = std::env::var_os("SHELL")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .chain(account_shell())
        .chain([PathBuf::from(fallback)]);
    for shell in found {
        if shell.is_absolute() && !shells.contains(&shell) {
            shells.push(shell);
        }
    }
    shells
}

#[cfg(unix)]
fn probe() -> Option<OsString> {
    if !login_shell_allowed(std::env::var_os(NO_LOGIN_SHELL).as_deref()) {
        return None;
    }
    let script = format!("printf '%s\\n' '{START}'; printenv PATH || true; printf '%s\\n' '{END}'");
    for shell in shell_candidates() {
        if !shell.is_file() {
            continue;
        }
        let mut command = Command::new(&shell);
        command.arg("-ilc").arg(&script);
        if let Some(path) = output_within(command, SHELL_TIMEOUT).and_then(|o| between_markers(&o))
        {
            return Some(path.into());
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut command = Command::new("/bin/launchctl");
        command.args(["getenv", "PATH"]);
        if let Some(path) = output_within(command, LAUNCHCTL_TIMEOUT)
            .map(|o| o.trim().to_owned())
            .filter(|o| !o.is_empty())
        {
            return Some(path.into());
        }
    }
    None
}

#[cfg(windows)]
fn probe() -> Option<OsString> {
    let script = format!(
        "Write-Output '{START}'; [Environment]::GetEnvironmentVariable('PATH'); Write-Output '{END}'"
    );
    for shell in ["pwsh.exe", "powershell.exe"] {
        let mut command = Command::new(shell);
        command.args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &script,
        ]);
        if let Some(path) = output_within(command, SHELL_TIMEOUT).and_then(|o| between_markers(&o))
        {
            return Some(path.into());
        }
    }
    None
}

static LOGIN_PATH: Mutex<Option<OsString>> = Mutex::new(None);

/// The login shell's PATH merged with the inherited one, minus the entries inside
/// the temporary directory ([`without_temporary`]), read once per process: up to a
/// few seconds the first time.
pub fn login_path() -> OsString {
    let mut cached = LOGIN_PATH.lock().unwrap_or_else(|p| p.into_inner());
    cached
        .get_or_insert_with(|| {
            let inherited = std::env::var_os("PATH");
            let merged = merge_paths(probe().as_deref(), inherited.as_deref());
            without_temporary(&merged, &std::env::temp_dir())
        })
        .clone()
}

/// The next [`login_path`] asks the shell again: a CLI installed since is found.
pub fn refresh_login_path() {
    *LOGIN_PATH.lock().unwrap_or_else(|p| p.into_inner()) = None;
    *LOGIN_ENV.lock().unwrap_or_else(|p| p.into_inner()) = None;
}

/// The environment of the user's login shell, read once per process like [`login_path`]
/// (a failed read too: a profile that hangs costs its timeout once), until
/// [`refresh_login_path`].
static LOGIN_ENV: Mutex<Option<std::collections::HashMap<String, String>>> = Mutex::new(None);

#[cfg(unix)]
fn probe_environment() -> std::collections::HashMap<String, String> {
    if !login_shell_allowed(std::env::var_os(NO_LOGIN_SHELL).as_deref()) {
        return std::collections::HashMap::new();
    }
    let script = format!("printf '%s\\n' '{START}'; /usr/bin/env -0; printf '%s\\n' '{END}'");
    for shell in shell_candidates() {
        if !shell.is_file() {
            continue;
        }
        let mut command = Command::new(&shell);
        command.arg("-ilc").arg(&script);
        let Some(output) = output_within(command, SHELL_TIMEOUT) else {
            continue;
        };
        let Some(from) = output
            .find(&format!("{START}\n"))
            .map(|i| i + START.len() + 1)
        else {
            continue;
        };
        let Some(len) = output[from..].find(END) else {
            continue;
        };
        return output[from..from + len]
            .split('\0')
            .filter_map(|pair| pair.split_once('='))
            .filter(|(name, value)| !name.is_empty() && !value.is_empty())
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
    }
    std::collections::HashMap::new()
}

/// Windows: an app inherits the user's variables, there is no profile to read.
#[cfg(not(unix))]
fn probe_environment() -> std::collections::HashMap<String, String> {
    std::collections::HashMap::new()
}

/// Values of `names` in the user's login shell, for what an app started from the
/// Finder did not inherit (`export GITHUB_TOKEN=…` in a profile). An unset one is absent.
pub fn login_variables(names: &[&str]) -> std::collections::HashMap<String, String> {
    if names.is_empty() {
        return std::collections::HashMap::new();
    }
    let mut cached = LOGIN_ENV.lock().unwrap_or_else(|p| p.into_inner());
    let environment = cached.get_or_insert_with(probe_environment);
    names
        .iter()
        .filter_map(|name| {
            let value = environment.get(*name)?;
            Some(((*name).to_owned(), value.clone()))
        })
        .collect()
}

#[cfg(unix)]
fn executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Open a program for shebang inspection. A FIFO swapped in after PATH
/// discovery must neither stall the open nor supply bytes for the probe.
pub fn open_program(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::File::options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.read(true).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::other("expected a regular program file"));
    }
    Ok(file)
}

/// A script that an application carries (`cmux.app/Contents/Resources/bin/grok`): a terminal puts
/// such wrappers first in its PATH, to start the user's program with something of its own. The
/// wrapper then looks for that program along a PATH it may not be given.
#[cfg(unix)]
fn application_script(path: &Path) -> bool {
    let bundled = |path: &Path| {
        path.ancestors().any(|dir| {
            dir.file_name() == Some(OsStr::new("Contents"))
                && dir.parent().and_then(Path::extension) == Some(OsStr::new("app"))
        })
    };
    let mut start = [0; 2];
    (bundled(path) || path.canonicalize().is_ok_and(|real| bundled(&real)))
        && open_program(path).is_ok_and(|mut file| file.read_exact(&mut start).is_ok())
        && start == *b"#!"
}

/// Every match of `name` along `path`, in order: with each extension of
/// `PATHEXT` on Windows, executable files elsewhere.
pub fn find_all(name: &str, path: &OsStr) -> Vec<PathBuf> {
    #[cfg(windows)]
    let names: Vec<String> = {
        let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let has_extension = Path::new(name).extension().is_some();
        let mut names: Vec<String> = extensions
            .split(';')
            .filter(|e| !e.is_empty())
            .map(|e| format!("{name}{}", e.to_ascii_lowercase()))
            .collect();
        if has_extension {
            names.insert(0, name.to_owned());
        }
        names
    };
    #[cfg(not(windows))]
    let names = [name.to_owned()];
    std::env::split_paths(path)
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .filter(|candidate| {
            #[cfg(unix)]
            return executable(candidate);
            #[cfg(not(unix))]
            return candidate.is_file();
        })
        .collect()
}

/// Engine discovery alone defers application scripts. Inspect headers only
/// until the caller finds a usable program, retaining PATH order within each group.
pub fn engine_programs(name: &str, path: &OsStr) -> impl Iterator<Item = PathBuf> {
    let found = find_all(name, path).into_iter();
    #[cfg(unix)]
    {
        let mut found = found;
        let mut scripts = std::collections::VecDeque::new();
        std::iter::from_fn(move || {
            for candidate in found.by_ref() {
                if !application_script(&candidate) {
                    return Some(candidate);
                }
                scripts.push_back(candidate);
            }
            scripts.pop_front()
        })
    }
    #[cfg(not(unix))]
    found
}

/// The program an npm `.cmd` shim starts, when it is an executable next to it:
/// `"%dp0%\node_modules\…\claude.exe" %*`. A script run by `cmd` would fail in a
/// sandbox that cannot read its parents, so only a real `.exe` is returned.
pub fn npm_shim_executable(shim: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(shim).ok()?;
    let dir = shim.parent()?;
    shim_target(&text)
        .map(|relative| dir.join(relative))
        .filter(|exe| exe.is_file())
}

/// The relative `.exe` a shim's text names after `%dp0%` or `%~dp0`.
pub fn shim_target(text: &str) -> Option<PathBuf> {
    for marker in ["%dp0%\\", "%~dp0\\", "%dp0%/", "%~dp0/"] {
        for (start, _) in text.match_indices(marker) {
            let rest = &text[start + marker.len()..];
            let end = rest.find(['"', '\r', '\n']).unwrap_or(rest.len());
            let target = rest[..end].trim();
            if target.to_ascii_lowercase().ends_with(".exe") && !target.contains("..") {
                return Some(target.split(['\\', '/']).collect());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_login_shell_is_skipped_only_when_asked() {
        assert!(login_shell_allowed(None));
        assert!(login_shell_allowed(Some(OsStr::new("0"))));
        assert!(!login_shell_allowed(Some(OsStr::new("1"))));
    }

    /// A per-session wrapper directory under the temporary directory (cmux's
    /// `cmux-cli-shims/<id>`) is dropped, written as is or through a link to it;
    /// installed places keep their order, and a root removes nothing.
    #[test]
    fn a_path_entry_inside_the_temporary_directory_is_dropped() {
        let temporary = tempfile::tempdir().unwrap();
        let shims = temporary.path().join("cmux-cli-shims").join("0CE8240D");
        std::fs::create_dir_all(&shims).unwrap();
        let installed = tempfile::tempdir().unwrap();
        let (first, second) = (installed.path().join("bin"), installed.path().join("local"));
        let path = std::env::join_paths([&first, &shims, &second]).unwrap();
        let kept = std::env::join_paths([&first, &second]).unwrap();
        assert_eq!(without_temporary(&path, temporary.path()), kept);
        // The temporary directory named through its resolved form, the entry as written.
        let resolved = temporary.path().canonicalize().unwrap();
        assert_eq!(without_temporary(&path, &resolved), kept);
        #[cfg(unix)]
        {
            let link = installed.path().join("link");
            std::os::unix::fs::symlink(&shims, &link).unwrap();
            let linked = std::env::join_paths([&first, &link, &second]).unwrap();
            assert_eq!(without_temporary(&linked, temporary.path()), kept);
        }
        let root = temporary.path().ancestors().last().unwrap();
        assert_eq!(without_temporary(&path, root), path);
        assert!(without_temporary(OsStr::new(""), temporary.path()).is_empty());
    }

    /// A terminal's wrapper gives way to the program it wraps, and still runs alone; a program an
    /// application carries keeps its place.
    #[cfg(unix)]
    #[test]
    fn a_script_carried_by_an_application_comes_after_the_installed_program() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("Term.app/Contents/Resources/bin");
        let installed = root.path().join("bin");
        let program = |folder: &Path, name: &str, content: &str| {
            std::fs::create_dir_all(folder).unwrap();
            let path = folder.join(name);
            std::fs::write(&path, content).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let wrapper = program(&bundle, "agent", "#!/bin/sh\n");
        let path = std::env::join_paths([&bundle, &installed]).unwrap();
        assert_eq!(
            engine_programs("agent", &path).next().as_ref(),
            Some(&wrapper)
        );
        let real = program(&installed, "agent", "#!/bin/sh\n");
        assert_eq!(find_all("agent", &path), [wrapper.clone(), real.clone()]);
        let links = root.path().join("links");
        std::fs::create_dir(&links).unwrap();
        let link = links.join("agent");
        std::os::unix::fs::symlink(&wrapper, &link).unwrap();
        let linked = std::env::join_paths([&links, &bundle, &installed]).unwrap();
        assert_eq!(
            engine_programs("agent", &linked).collect::<Vec<_>>(),
            [real, link, wrapper]
        );
        let carried = program(&bundle, "tool", "\u{7f}ELF");
        let other = program(&installed, "tool", "#!/bin/sh\n");
        assert_eq!(
            engine_programs("tool", &path).collect::<Vec<_>>(),
            [carried, other]
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_replacing_an_application_script_never_waits_for_a_writer() {
        let root = tempfile::tempdir().unwrap();
        let bundle = root.path().join("Term.app/Contents");
        std::fs::create_dir_all(&bundle).unwrap();
        let path = bundle.join("agent");
        let fifo = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid C path in this test's private directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o700) }, 0);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(application_script(&path));
        });
        assert_eq!(receive.recv_timeout(Duration::from_secs(2)), Ok(false));
        assert!(open_program(&bundle.join("agent")).is_err());
    }

    /// Only the names asked come back, and a name is never shell code: the shell runs
    /// one fixed script, whatever is asked.
    #[cfg(unix)]
    #[test]
    fn login_variables_gives_only_the_names_asked() {
        let found = login_variables(&["ORCHARNESS_KERNEL_NO_SUCH_VARIABLE_X", "A;touch /tmp/x"]);
        assert!(found.is_empty(), "{:?}", found.keys());
        assert!(login_variables(&[]).is_empty());
    }

    #[test]
    fn only_the_text_between_the_markers_counts() {
        let noisy = format!("Welcome!\n{START}\n/opt/homebrew/bin:/usr/bin\n{END}\nbye");
        assert_eq!(
            between_markers(&noisy).as_deref(),
            Some("/opt/homebrew/bin:/usr/bin")
        );
        assert_eq!(between_markers(&format!("{START}\n\n{END}")), None);
        assert_eq!(between_markers(&format!("{START} /bin")), None);
        assert_eq!(between_markers("PATH=/bin"), None);
    }

    #[test]
    fn the_shell_path_comes_first_without_duplicates() {
        let join = |parts: &[&str]| std::env::join_paths(parts).unwrap();
        let shell = join(&["/opt/homebrew/bin", "/usr/bin", "/opt/homebrew/bin"]);
        let inherited = join(&["/usr/bin", "", "/bin"]);
        let merged = merge_paths(Some(&shell), Some(&inherited));
        let entries: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(
            entries,
            ["/opt/homebrew/bin", "/usr/bin", "/bin"].map(PathBuf::from)
        );
        assert_eq!(
            merge_paths(None, Some(&inherited)),
            join(&["/usr/bin", "/bin"])
        );
        assert!(merge_paths(None, None).is_empty());
    }

    #[test]
    fn a_shim_leads_to_its_executable_only() {
        let shim = "@ECHO off\r\nSET dp0=%~dp0\r\n\"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\bin\\claude.exe\"   %*\r\n";
        assert_eq!(
            shim_target(shim),
            Some(
                [
                    "node_modules",
                    "@anthropic-ai",
                    "claude-code",
                    "bin",
                    "claude.exe"
                ]
                .iter()
                .collect()
            )
        );
        let node = "\"%_prog%\"  \"%dp0%\\node_modules\\@anthropic-ai\\claude-code\\cli.js\" %*";
        assert_eq!(shim_target(node), None);
        assert_eq!(shim_target("\"%dp0%\\..\\evil.exe\""), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_executable_files_are_found() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("tool"), "x").unwrap();
        std::fs::write(b.join("tool"), "x").unwrap();
        std::fs::set_permissions(b.join("tool"), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([&a, &b]).unwrap();
        assert_eq!(find_all("tool", &path), vec![b.join("tool")]);
    }

    #[cfg(unix)]
    #[test]
    fn a_shell_that_hangs_is_cut_off() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "sleep 30"]);
        let started = Instant::now();
        assert_eq!(output_within(command, Duration::from_millis(200)), None);
        assert!(started.elapsed() < Duration::from_secs(5));
        let mut command = Command::new("/bin/sh");
        command.args([
            "-c",
            &format!("echo noise; echo {START}; echo /x; echo {END}"),
        ]);
        let out = output_within(command, SHELL_TIMEOUT).unwrap();
        assert_eq!(between_markers(&out).as_deref(), Some("/x"));
    }
}

#[cfg(all(test, unix))]
#[path = "shell_path_tests.rs"]
mod capture_tests;
