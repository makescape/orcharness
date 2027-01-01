//! `attach --data <dir>`: what a client runs through `ssh` to reach the daemon of a machine, as
//! `orcharness-kernel-server attach` (`docs/agents/remote-hosts.md`). SSH is the only way in and
//! its login the only credential: nothing listens but the daemon's private socket.
//!
//! It starts the daemon of `<dir>` when none answers, in a session of its own, so that neither
//! the end of `attach` nor a cut of the link ends it, then joins its standard streams to the
//! daemon's socket. The daemon leaves a client that does not read for half a second; a slow link
//! is not one: what it has not taken yet waits here.

use super::*;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::process::Child;

/// How long a daemon gets to answer, including recovery before binding its socket.
const START_WAIT: Duration = Duration::from_secs(15);
/// What may wait for the link, in bytes: many times the longest thread, which is one answer.
/// Past it the daemon meets a client that does not read, and leaves it.
const LAG: usize = 64 * 1024 * 1024;
/// What one read of the daemon takes, and one write to the link gives.
const BLOCK: usize = 64 * 1024;
/// Once the client has said its last word, how long the answers still due get.
const LAST_ANSWERS: Duration = Duration::from_secs(30);
/// How long the login shell gets to say its PATH.
const SHELL_WAIT: Duration = Duration::from_secs(5);
/// `1`: no login shell is started. The Kernel reads the same variable.
const NO_LOGIN_SHELL: &str = "ORCHARNESS_KERNEL_NO_LOGIN_SHELL";

pub(super) fn attach(folder: &Path) -> Result<(), String> {
    let data = opened(folder)?;
    // Said here, before anything is written: else the reason would be in a log of that folder.
    dedicated(&data, false)?;
    os::set_private_dir(&data).map_err(|error| error.to_string())?;
    let daemon = reach(&data)?;
    relay(daemon).map_err(|error| error.to_string())
}

/// A connection to the daemon of `socket`, once it has answered on it: one that is ending may
/// still take a connection, to say nothing.
pub(super) fn answering(socket: &Path, wait: Duration) -> Option<UnixStream> {
    let mut stream = UnixStream::connect(socket).ok()?;
    stream.set_read_timeout(Some(wait)).ok()?;
    stream
        .write_all(b"{\"id\":0,\"method\":\"server_version\"}\n")
        .ok()?;
    // Byte by byte: what follows this line is for the client.
    let mut byte = [0];
    while byte != *b"\n" {
        stream.read_exact(&mut byte).ok()?;
    }
    stream.set_read_timeout(None).ok()?;
    Some(stream)
}

/// The daemon of `data`, started when none answers. Two clients that come together each start
/// one: the second finds that the first answers and ends, and both reach the first.
fn reach(data: &Path) -> Result<UnixStream, String> {
    let socket = data.join(SOCKET);
    if let Some(daemon) = answering(&socket, START_WAIT) {
        return Ok(daemon);
    }
    let log = data.join(LOG);
    let (mut child, before, started) =
        start(data, &log).map_err(|error| format!("could not start the Bash daemon: {error}"))?;
    loop {
        let ended = child.try_wait().map_err(|error| error.to_string())?;
        let elapsed = started.elapsed();
        let left = START_WAIT.saturating_sub(elapsed);
        if !left.is_zero()
            && let Some(daemon) = answering(&socket, left)
        {
            return Ok(daemon);
        }
        if ended.is_some_and(|status| !status.success()) && !wait_for_peer(elapsed) {
            return Err(reason(&log, before));
        }
        if left.is_zero() {
            return Err(format!(
                "the Bash daemon did not answer within {} s: see {}",
                START_WAIT.as_secs(),
                log.display()
            ));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// A child that exits after the lock timeout may have lost to a daemon still recovering.
fn wait_for_peer(elapsed: Duration) -> bool {
    (LOCK_WAIT..START_WAIT).contains(&elapsed)
}

/// The daemon, the length of its log before it and the start of its socket deadline.
fn start(data: &Path, log: &Path) -> std::io::Result<(Child, u64, Instant)> {
    let output =
        os::nofollow(os::private(OpenOptions::new().create(true).append(true))).open(log)?;
    let before = output.metadata()?.len();
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("--data")
        .arg(data)
        .stdin(Stdio::null())
        .stderr(output.try_clone()?)
        .stdout(output);
    if let Some(path) = login_path() {
        command.env("PATH", path);
    }
    let started = Instant::now();
    Ok((os::new_session(&mut command).spawn()?, before, started))
}

/// Why a daemon ended as it started: its last word in the log, past `before`.
fn reason(log: &Path, before: u64) -> String {
    let mut said = String::new();
    let _ = File::open(log).and_then(|mut file| {
        file.seek(std::io::SeekFrom::Start(before))?;
        file.read_to_string(&mut said)
    });
    let last = said.lines().rev().find(|line| !line.trim().is_empty());
    match last {
        Some(last) => last.strip_prefix("error: ").unwrap_or(last).to_owned(),
        None => format!("the Bash daemon ended as it started: see {}", log.display()),
    }
}

/// The PATH of the account's login shell, then what ours has more: `ssh` runs a command without
/// the user's profile, which names the folders of the engines (`~/.local/bin`). None: as is.
fn login_path() -> Option<OsString> {
    const MARK: &str = "__ORCHARNESS_BASH_PATH__";
    if std::env::var_os(NO_LOGIN_SHELL).is_some_and(|value| value == "1") {
        return None;
    }
    let shell = PathBuf::from(std::env::var_os("SHELL")?);
    if !shell.is_absolute() {
        return None;
    }
    let mut command = Command::new(shell);
    command
        .arg("-ilc")
        .arg(format!("printf '{MARK}%s{MARK}' \"$PATH\""))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = os::new_session(&mut command).spawn().ok()?;
    let mut output = child.stdout.take()?.take(1024 * 1024);
    let (found, path) = channel();
    thread::spawn(move || {
        // The profile may print around it, and leave behind a process that keeps the pipe.
        let (mut said, mut block) = (Vec::new(), [0; 4096]);
        while let Ok(read @ 1..) = output.read(&mut block) {
            said.extend_from_slice(&block[..read]);
            let said = String::from_utf8_lossy(&said);
            if let [_, path, _] = said.split(MARK).collect::<Vec<_>>()[..] {
                let _ = found.send(path.to_owned());
                return;
            }
        }
    });
    let path = path.recv_timeout(SHELL_WAIT).ok();
    os::kill_group(child.id());
    let _ = child.wait();
    let (path, ours) = (path?, std::env::var_os("PATH").unwrap_or_default());
    let mut folders: Vec<PathBuf> = Vec::new();
    for folder in std::env::split_paths(&path).chain(std::env::split_paths(&ours)) {
        if folder.is_absolute() && !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    std::env::join_paths(folders).ok()
}

/// Joins the standard streams to `daemon` until either side is gone. The daemon goes on.
fn relay(mut daemon: UnixStream) -> std::io::Result<()> {
    let mut link = os::take_stdout()?;
    let mut said = daemon.try_clone()?;
    let waiting = Arc::new(Waiting::new(LAG));
    let filled = Arc::clone(&waiting);
    thread::spawn(move || {
        let mut block = vec![0; BLOCK];
        while let Ok(read @ 1..) = said.read(&mut block) {
            filled.put(&block[..read]);
        }
        filled.end();
    });
    thread::spawn(move || {
        while let Some(block) = waiting.take() {
            if link.write_all(&block).is_err() {
                break;
            }
        }
        // The daemon or the link is gone. The other thread still waits for the client's words.
        std::process::exit(0);
    });
    // An error is a client gone too.
    let _ = std::io::copy(&mut std::io::stdin(), &mut daemon);
    // Nothing more to ask: the daemon ends the connection once it has answered.
    let _ = daemon.shutdown(std::net::Shutdown::Write);
    thread::sleep(LAST_ANSWERS);
    Ok(())
}

/// What the daemon said and the link has not taken, at most `limit` bytes.
struct Waiting {
    limit: usize,
    held: Mutex<Held>,
    changed: Condvar,
}

#[derive(Default)]
struct Held {
    blocks: VecDeque<Vec<u8>>,
    bytes: usize,
    ended: bool,
}

impl Waiting {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            held: Mutex::default(),
            changed: Condvar::new(),
        }
    }

    /// Waits for room: the daemon then finds nobody reading.
    fn put(&self, bytes: &[u8]) {
        let held = self.held.lock().unwrap();
        let full = |held: &mut Held| held.bytes > 0 && held.bytes + bytes.len() > self.limit;
        let mut held = self.changed.wait_while(held, full).unwrap();
        held.bytes += bytes.len();
        match held.blocks.back_mut() {
            // Many short events: one block.
            Some(last) if last.len() + bytes.len() <= BLOCK => last.extend_from_slice(bytes),
            _ => held.blocks.push_back(bytes.to_vec()),
        }
        self.changed.notify_all();
    }

    /// The next block, awaited; none once the daemon has said its last and all is taken.
    fn take(&self) -> Option<Vec<u8>> {
        let held = self.held.lock().unwrap();
        let empty = |held: &mut Held| held.blocks.is_empty() && !held.ended;
        let mut held = self.changed.wait_while(held, empty).unwrap();
        let block = held.blocks.pop_front()?;
        held.bytes -= block.len();
        self.changed.notify_all();
        Some(block)
    }

    fn end(&self) {
        self.held.lock().unwrap().ended = true;
        self.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_waits_for_the_link_is_whole_in_order_and_bounded() {
        let waiting = Arc::new(Waiting::new(3 * BLOCK));
        let sent: Vec<u8> = (0..10 * BLOCK).map(|n| (n % 251) as u8).collect();
        let (filled, bytes) = (Arc::clone(&waiting), sent.clone());
        let (progress, put) = channel();
        let writer = thread::spawn(move || {
            for part in bytes.chunks(1000) {
                filled.put(part);
                progress.send(part.len()).unwrap();
            }
            filled.end();
        });
        // Nobody takes anything: the writer stops at the limit.
        let mut held = 0;
        while let Ok(more) = put.recv_timeout(Duration::from_millis(300)) {
            held += more;
        }
        assert!(held <= 3 * BLOCK && held > 2 * BLOCK, "{held}");
        assert!(!writer.is_finished());
        let mut read = Vec::new();
        while let Some(block) = waiting.take() {
            assert!(block.len() <= BLOCK);
            read.extend(block);
        }
        writer.join().unwrap();
        assert!(read == sent);
        assert!(waiting.take().is_none());
    }

    #[test]
    fn a_launcher_that_lost_the_lock_can_still_reach_the_recovering_daemon() {
        assert!(!wait_for_peer(Duration::ZERO));
        assert!(wait_for_peer(LOCK_WAIT));
        assert!(wait_for_peer(Duration::from_secs(12)));
        assert!(!wait_for_peer(START_WAIT));
    }

    #[test]
    fn status_reports_startup_errors_while_the_session_lock_is_held() {
        let data = tempfile::tempdir().unwrap();
        let daemon = Arc::new(Daemon {
            org: Default::default(),
            data: data.path().into(),
            state: Mutex::default(),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        let served = Arc::clone(&daemon);
        let mut output = tempfile::tempfile().unwrap();
        let writer = Arc::new(Writer::new(Output::Stdio(output.try_clone().unwrap())));
        let starting = daemon.state.lock().unwrap();
        let (done, received) = channel();
        let client = thread::spawn(move || {
            let request = br#"{"id":1,"method":"harness_status"}"#;
            served
                .connection(&request[..], &writer, &[json!({"error":"cut"})])
                .unwrap();
            writer.settle(Duration::from_secs(1));
            done.send(()).unwrap();
        });
        let ready = received.recv_timeout(Duration::from_secs(5));
        drop(starting);
        client.join().unwrap();
        ready.unwrap();
        output.rewind().unwrap();
        let answer: Value = serde_json::from_reader(output).unwrap();
        assert_eq!(answer["result"]["unreadableSessions"][0]["error"], "cut");
    }

    #[test]
    fn a_client_is_answered_while_a_session_that_starts_keeps_the_others_waiting() {
        let data = tempfile::tempdir().unwrap();
        let socket = data.path().join(SOCKET);
        let listener = UnixListener::bind(&socket).unwrap();
        let daemon = Arc::new(Daemon {
            org: Default::default(),
            data: data.path().into(),
            state: Mutex::default(),
            settled: Condvar::new(),
            ending: AtomicBool::new(false),
        });
        let served = Arc::clone(&daemon);
        let listening = thread::spawn(move || listen(listener, served, Arc::from([])));
        // As `harness_start` does while Git makes a worktree.
        let starting = daemon.state.lock().unwrap();
        assert!(answering(&socket, Duration::from_secs(5)).is_some());
        drop(starting);
        // One that ends says nothing to the next client, which looks for another daemon.
        daemon.ending.store(true, Ordering::Release);
        assert!(answering(&socket, Duration::from_secs(5)).is_none());
        listening.join().unwrap().unwrap();
    }

    #[test]
    fn a_block_larger_than_the_limit_still_goes_through() {
        let waiting = Waiting::new(10);
        waiting.put(&[7; 100]);
        assert_eq!(waiting.take(), Some(vec![7; 100]));
    }
}
