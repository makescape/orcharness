//! Regressions use a real shell and a handshake, not a sleeping shell.
use super::*;
use std::sync::mpsc;

const BUDGET: Duration = Duration::from_secs(1);

struct Holder(PathBuf);

impl Holder {
    fn state(&self) -> Option<Vec<i32>> {
        std::fs::read_to_string(self.0.join("holder"))
            .ok()?
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .ok()
    }
}

impl Drop for Holder {
    fn drop(&mut self) {
        if let Some(state) = self.state() {
            // SAFETY: this PID was recorded by our own fixture in a private tempdir.
            let result = unsafe { libc::kill(state[0], libc::SIGKILL) };
            if result < 0 {
                let error = std::io::Error::last_os_error();
                assert_eq!(error.raw_os_error(), Some(libc::ESRCH), "{error}");
            }
        }
    }
}

fn inherited_stdout_is_bounded(escape: bool) {
    let dir = tempfile::tempdir().unwrap();
    let fixture = dir.path().join("holder.py");
    std::fs::write(&fixture, include_str!("shell_path_fixture.py")).unwrap();
    let fifo =
        std::ffi::CString::new(dir.path().join("ready").as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: a valid C path to a new FIFO under this test's private tempdir.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    let holder = Holder(dir.path().to_owned());
    let mut command = Command::new("/bin/sh");
    command.args([
        "-c",
        r#"printf '%s' "$$" > "$1/shell"; python3 "$1/holder.py" "$1" "$2" & read ready < "$1/ready"; test "$ready" = ready || exit 2; printf '__ORCHARNESS_KERNEL_ENV_PATH_START__/nominal__ORCHARNESS_KERNEL_ENV_PATH_END__'; exit 0"#,
        "path-probe-fixture",
    ]);
    command
        .arg(dir.path())
        .arg(if escape { "yes" } else { "no" });
    let (send, receive) = mpsc::channel();
    let started = Instant::now();
    let worker = std::thread::spawn(move || {
        let result = output_within(command, BUDGET);
        send.send((result, started.elapsed())).unwrap();
    });
    // First prove that the main shell has exited while the holder is live,
    // before the production deadline. No assertion can strand the holder thread.
    let mut observed = None;
    while started.elapsed() < BUDGET {
        if let (Ok(shell), Some(state)) = (
            std::fs::read_to_string(dir.path().join("shell")),
            holder.state(),
        ) {
            let shell: i32 = shell.parse().unwrap();
            // SAFETY: signal 0 only inspects the two recorded fixture PIDs.
            let shell_gone = unsafe { libc::kill(shell, 0) } < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
            // WNOWAIT deliberately leaves an exited leader as a zombie, reserving
            // its group ID until capture cleanup; that is exit, not a live shell.
            let status = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &shell.to_string()])
                .output()
                .unwrap();
            let status = String::from_utf8(status.stdout).unwrap();
            let shell_exited = shell_gone || status.trim_start().starts_with('Z');
            let holder_live = unsafe { libc::kill(state[0], 0) } == 0;
            if shell_exited && holder_live {
                eprintln!(
                    "shell exited before deadline: pid={shell}, status={status:?}; holder pid/group/session={state:?}; elapsed={:?}; escaped={escape}",
                    started.elapsed()
                );
                observed = Some(state);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let outcome = receive.recv_timeout(Duration::from_secs(2));
    let returned_before_watchdog = outcome.is_ok();
    if !returned_before_watchdog {
        eprintln!(
            "WATCHDOG: shell already exited but output_within still waits for descendant stdout"
        );
    }
    let state_before_cleanup = holder.state().map(|state| {
        // SIGKILL delivery is asynchronous; observe termination without assuming
        // the holder has already been scheduled by the time output_within returns.
        let limit = Instant::now() + Duration::from_millis(200);
        let status = loop {
            let status = Command::new("/bin/ps")
                .args(["-o", "stat=", "-p", &state[0].to_string()])
                .output()
                .unwrap();
            let status = String::from_utf8(status.stdout).unwrap();
            if escape
                || status.trim().is_empty()
                || status.trim_start().starts_with('Z')
                || Instant::now() >= limit
            {
                break status;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        eprintln!("holder status before watchdog cleanup: {status:?}; escaped={escape}");
        !status.trim().is_empty() && !status.trim_start().starts_with('Z')
    });
    drop(holder); // Also cleans up the intentionally escaped descendant.
    let (result, elapsed) = outcome.unwrap_or_else(|_| {
        receive
            .recv_timeout(Duration::from_secs(2))
            .expect("watchdog cleanup must release the old reader")
    });
    worker.join().unwrap();
    eprintln!(
        "capture returned {result:?} after {elapsed:?}; before watchdog={returned_before_watchdog}"
    );
    let state = observed.expect("shell must exit and holder must handshake before deadline");
    // The probe leads a session itself: a holder that stayed is in the shell's
    // group, one that escaped leads its own.
    assert_eq!(state[1] == state[0], escape, "session escape control");
    assert!(
        returned_before_watchdog,
        "capture exceeded its deadline after the shell exited"
    );
    assert_eq!(
        state_before_cleanup,
        Some(escape),
        "only the escaped descendant may survive group cleanup"
    );
    assert_eq!(
        result, None,
        "incomplete stdout must not be accepted as a nominal PATH"
    );
    assert!(
        elapsed >= BUDGET,
        "fixture did not exercise the capture deadline"
    );
    assert!(elapsed < BUDGET + Duration::from_millis(500), "{elapsed:?}");
}

#[test]
fn an_exited_shell_with_inherited_stdout_is_still_bounded() {
    inherited_stdout_is_bounded(false);
}

#[test]
fn an_escaped_stdout_holder_cannot_extend_the_deadline() {
    inherited_stdout_is_bounded(true);
}

/// With only a group of its own, an interactive shell takes the foreground of the
/// terminal the app was started from, and stops whoever reads it.
#[test]
fn the_probe_leads_a_session_without_a_controlling_terminal() {
    let mut command = Command::new("python3");
    command.args([
        "-c",
        "import os\ntry:\n    os.close(os.open('/dev/tty', os.O_RDWR))\n    tty = 'terminal'\nexcept OSError:\n    tty = 'none'\nprint(os.getpid(), os.getsid(0), tty)",
    ]);
    let output = output_within(command, SHELL_TIMEOUT).unwrap();
    let fields: Vec<&str> = output.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "{output}");
    assert_eq!(fields[0], fields[1], "pid and session: {output}");
    assert_eq!(fields[2], "none", "{output}");
}

#[test]
fn complete_output_and_nonzero_exit_keep_the_nominal_contract() {
    let mut command = Command::new("python3");
    command.args([
        "-c",
        "import os; os.write(1, b'x' * 262144); raise SystemExit(7)",
    ]);
    let output = output_within(command, SHELL_TIMEOUT).unwrap();
    assert_eq!(output, "x".repeat(262144));
}

#[test]
fn malformed_utf8_is_a_capture_failure_not_a_partial_path() {
    let mut command = Command::new("python3");
    command.args(["-c", "import os; os.write(1, bytes([255]))"]);
    assert_eq!(output_within(command, SHELL_TIMEOUT), None);
}
