//! The way out of an engine's network namespace (`Services::EngineLoopback`). Its
//! loopback is its own: the engine binds an ephemeral port there and talks to its
//! own server, and reaches nothing else by itself. Processes of the launcher give it
//! the rest, in two [`Lane`]s that share nothing (the CONNECT proxy's, the forwarded
//! ports'), each with the two processes below:
//!
//! - the egress helper, forked before the namespaces, in the user's network: it
//!   answers `host` (connect to it on port 443) and `loopback port` (connect to a
//!   forwarded port of the machine's 127.0.0.1) by passing the connected socket back
//!   (`SCM_RIGHTS`). It resolves the name itself and refuses, after the resolution,
//!   any address of this machine (its interfaces) or of its link ([`refused`]).
//!   Its workers answer in any order, and neither it nor the forwarder ever waits
//!   on the other to write. Confined like an engine: TCP out to 443, 53 and the
//!   forwarded ports; it may start threads, being outside the PID namespace;
//! - the forwarder, forked by the init inside the namespace: a CONNECT proxy on
//!   127.0.0.1 (`HTTPS_PROXY` of the program, opened by a TLS ClientHello's framing
//!   only, [`tls_start`]) and one listener per forwarded port,
//!   whose connections it asks the helper for, then copies both ways. One thread,
//!   one `poll(2)` loop: nothing in the namespace may start a thread. Confined to no
//!   file at all and no connection of its own.

use super::filter;
use super::plan::Plan;
use super::rules;
use super::run::{open_fds, quiet, SETUP_FAILED};
use crate::Services;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::PipeWriter;
use std::io::{ErrorKind, Read, Write};
use std::net::{
    IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs,
};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

/// `NO_PROXY` of the program: its own server, reached directly.
pub(crate) const NO_PROXY: &str = "127.0.0.1,localhost,::1";
/// The one port the proxy opens to the outside.
const HTTPS: u16 = 443;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest CONNECT request read before the answer.
const HEADER_LIMIT: usize = 8 * 1024;
/// Bytes held per direction before reading stops.
const BUFFER: usize = 64 * 1024;

/// Workers of the hosts' helper resolving and connecting at once.
const WORKERS: usize = 8;
/// Workers of the forwarded ports' helper.
const LOOPBACK_WORKERS: usize = 2;
/// Requests the helper holds at once; past it, it reads no more until the forwarder
/// takes its answers.
const HELPER_HELD: usize = 256;

/// One message per request to the helper ([`request`]): its kind, the link's id, the
/// milliseconds it may take, then a host name or a port.
const ASK_HOST: u8 = b'H';
const ASK_LOOPBACK: u8 = b'L';
/// The forwarder forgot this link ([`message`] with no text): its request is dropped.
const CANCEL: u8 = b'C';
/// The helper's answer, in any order: its code, the link's id, then the socket
/// (`SCM_RIGHTS`) or a reason.
const CONNECTED: u8 = 0;
const REFUSED: u8 = 1;
const FAILED: u8 = 2;
/// The helper's first message: its workers started, or why not (then it ends).
const READY: u8 = 3;
const NOT_READY: u8 = 4;
/// How long the init waits for a lane to say it is ready.
const READY_TIMEOUT: Duration = Duration::from_secs(10);

const ESTABLISHED: &[u8] = b"HTTP/1.1 200 Connection established\r\n\r\n";
const BAD_REQUEST: &str = "400 Bad Request";
const FORBIDDEN: &str = "403 Forbidden";
const NOT_ALLOWED: &str = "405 Method Not Allowed";
const BAD_GATEWAY: &str = "502 Bad Gateway";

/// The two ways out of the namespace, which share nothing: neither process, socket
/// pair, queue, worker nor limit. CONNECT traffic, however much of it, never delays a
/// forwarded port (the user's model server).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lane {
    /// The CONNECT proxy, to port 443 of other hosts.
    Hosts,
    /// The forwarded ports of 127.0.0.1.
    Loopback,
}

impl Lane {
    /// What this lane's helper answers, with how many workers.
    fn helper(self, ports: Vec<u16>) -> (Arc<Answer>, usize) {
        match self {
            Lane::Hosts => (Arc::new(|job: &Job| answer(job, &[])), WORKERS),
            Lane::Loopback => (
                Arc::new(move |job: &Job| match job.kind {
                    ASK_LOOPBACK => answer(job, &ports),
                    _ => Err((REFUSED, "unknown request".into())),
                }),
                LOOPBACK_WORKERS,
            ),
        }
    }
}

/// A lane's helper as the init sees it: its end of the pair, and a pidfd of the
/// process, which says whether it still runs (it is the launcher's child, not the
/// init's: `waitpid` is not the init's to call).
pub(crate) struct HelperEnd {
    channel: OwnedFd,
    process: OwnedFd,
}

impl HelperEnd {
    /// `channel` and a pidfd of `pid`: opened by the launcher right after the fork,
    /// while `pid` is its unreaped child, so that it is that process for sure.
    pub(crate) fn new(channel: OwnedFd, pid: libc::pid_t) -> Result<Self, String> {
        Ok(HelperEnd {
            channel,
            process: pidfd(pid).map_err(|e| format!("pidfd of the network egress: {e}"))?,
        })
    }

    /// Its descriptors, for the launcher to close once the init has them.
    pub(crate) fn fds(&self) -> [RawFd; 2] {
        [self.channel.as_raw_fd(), self.process.as_raw_fd()]
    }
}

/// A pidfd of `pid` (close-on-exec).
fn pidfd(pid: libc::pid_t) -> std::io::Result<OwnedFd> {
    // SAFETY: plain syscall returning a new descriptor, owned below.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: a descriptor just opened and owned by nobody else.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// Forks the egress helper of `lane`, which serves until the launcher dies or the
/// forwarder closes its end; returns that end (close-on-exec) and its pid, for the
/// launcher to reap. Before the namespaces.
pub(crate) fn start_helper(plan: &Plan, lane: Lane) -> Result<(OwnedFd, libc::pid_t), String> {
    let (ours, theirs) = socket_pair()?;
    // SAFETY: plain syscall.
    let launcher = unsafe { libc::getpid() };
    // SAFETY: no other thread exists in the launcher.
    match unsafe { libc::fork() } {
        -1 => Err(format!("fork: {}", std::io::Error::last_os_error())),
        0 => {
            drop(ours);
            // SAFETY: plain syscalls.
            unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
            if unsafe { libc::getppid() } != launcher {
                std::process::exit(SETUP_FAILED);
            }
            // Out of the caller's process group: a ^C sent to it reaches the launcher,
            // which passes it on to the program, never this helper, which the engine
            // still needs if it carries on. It still dies with the launcher.
            // SAFETY: plain syscall.
            unsafe { libc::setpgid(0, 0) };
            quiet(&open_fds(), &[theirs.as_raw_fd()]);
            let own = Plan {
                denied: plan.denied.clone(),
                loopback_ports: plan.loopback_ports.clone(),
                ..Plan::nothing(Services::Engine)
            };
            let confined = confine(&own);
            if let Err(reason) = confined {
                eprintln!("orcharness-kernel-sandbox-launch: network egress: {reason}");
                std::process::exit(SETUP_FAILED);
            }
            let (answer, workers) = lane.helper(plan.loopback_ports.clone());
            serve(&theirs, answer, workers);
            std::process::exit(0)
        }
        helper => Ok((ours, helper)),
    }
}

/// Landlock under `plan`, then the seccomp filter of an engine. Without the
/// launcher's securebits: neither helper executes anything, and the egress helper,
/// outside the user namespace, has no right to set them.
fn confine(plan: &Plan) -> Result<(), String> {
    let filter = filter::program(Services::Engine)?;
    rules::restrict(plan)?;
    filter::apply(&filter)
}

fn socket_pair() -> Result<(OwnedFd, OwnedFd), String> {
    let mut fds = [0; 2];
    let kind = libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC;
    // SAFETY: plain syscall filling two descriptors, owned below.
    if unsafe { libc::socketpair(libc::AF_UNIX, kind, 0, fds.as_mut_ptr()) } != 0 {
        return Err(format!("socket pair: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: descriptors just opened and owned by nobody else.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// One request, as a worker takes it.
struct Job {
    id: u64,
    kind: u8,
    text: String,
    /// When its link's own deadline passes in the forwarder.
    deadline: Monotonic,
    /// Set when the forwarder forgets its link ([`CANCEL`]).
    cancelled: Arc<AtomicBool>,
}

impl Job {
    /// Its link is gone, or will be before an answer can reach it.
    fn over(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || monotonic_now() >= self.deadline
    }
}

/// What the helper does of one request: a connected socket, or the code and reason of
/// its refusal.
type Answer = dyn Fn(&Job) -> Result<TcpStream, (u8, String)> + Send + Sync;

/// Answers of the workers, with their request's id.
type Done = mpsc::Sender<(u64, Result<TcpStream, (u8, String)>)>;

/// Starts `count` workers taking their jobs from `jobs`; whether they all started.
fn workers(
    count: usize,
    jobs: mpsc::Receiver<Job>,
    done: &Done,
    wake: &Arc<PipeWriter>,
    answer: &Arc<Answer>,
) -> std::io::Result<()> {
    let jobs = Arc::new(Mutex::new(jobs));
    (0..count).try_for_each(|_| {
        let (jobs, done, wake, answer) = (jobs.clone(), done.clone(), wake.clone(), answer.clone());
        std::thread::Builder::new()
            .spawn(move || loop {
                let job = jobs.lock().ok().and_then(|jobs| jobs.recv().ok());
                let Some(job) = job else {
                    return;
                };
                // Its client left meanwhile: nothing resolved nor connected for it.
                let result = match job.over() {
                    true => Err((FAILED, "request dropped".into())),
                    false => answer(&job),
                };
                if done.send((job.id, result)).is_err() {
                    return;
                }
                let _ = (&*wake).write(&[1]);
            })
            .map(drop)
    })
}

/// The helper's loop, until the other end is closed. Its workers resolve and connect,
/// a slow name holding one of them only, never a forwarded port, which has workers
/// of its own; a request whose link the forwarder forgot ([`CANCEL`]) or whose
/// deadline passed is dropped before it is resolved and between two addresses. This
/// thread reads the requests and writes the answers, never blocked on either: past
/// [`HELPER_HELD`] requests held, it reads no more until the forwarder takes answers,
/// which it always does. Threads are allowed here: the helper is outside the PID
/// namespace.
///
/// Its first message says whether it is ready ([`READY`], its workers started) or
/// why not ([`NOT_READY`], then it ends): the init reads it ([`helper_ready`]) before
/// the program starts.
fn serve(socket: &OwnedFd, answer: Arc<Answer>, count: usize) {
    let (done_tx, done) = mpsc::channel();
    let (jobs, jobs_rx) = mpsc::channel::<Job>();
    // A byte per answer made, so that `poll` wakes for it.
    let started = std::io::pipe().and_then(|(wake_r, wake_w)| {
        nonblocking(wake_r.as_raw_fd())?;
        nonblocking(wake_w.as_raw_fd())?;
        let wake_w = Arc::new(wake_w);
        workers(count, jobs_rx, &done_tx, &wake_w, &answer)?;
        Ok(wake_r)
    });
    let wake_r = match started {
        Ok(wake_r) => wake_r,
        Err(e) => {
            let reason = format!("workers not started: {e}");
            let _ = send(socket, &message(NOT_READY, 0, reason.as_bytes()), None, 0);
            return;
        }
    };
    if send(socket, &message(READY, 0, b""), None, 0).is_err() {
        return;
    }
    drop(done_tx);
    // Requests read and not answered yet, with what cancels them.
    let mut held: BTreeMap<u64, Arc<AtomicBool>> = BTreeMap::new();
    let mut outbox: VecDeque<(u64, Vec<u8>, Option<TcpStream>)> = VecDeque::new();
    let mut buffer = [0u8; 512];
    loop {
        let mut drained = [0u8; 64];
        while matches!((&wake_r).read(&mut drained), Ok(read) if read > 0) {}
        while let Ok((id, result)) = done.try_recv() {
            outbox.push_back(match result {
                Ok(stream) => (id, message(CONNECTED, id, b""), Some(stream)),
                Err((code, reason)) => (id, message(code, id, reason.as_bytes()), None),
            });
        }
        while let Some((id, bytes, stream)) = outbox.front_mut() {
            // Cancelled since its worker connected: no socket travels for nobody.
            let cancelled = held.get(id).is_some_and(|c| c.load(Ordering::Relaxed));
            if stream.is_some() && cancelled {
                held.remove(id);
                outbox.pop_front();
                continue;
            }
            let fd = stream.as_ref().map(AsRawFd::as_raw_fd);
            match send(socket, bytes, fd, libc::MSG_DONTWAIT) {
                Ok(()) => {
                    held.remove(id);
                    outbox.pop_front();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                // The socket could not travel (`ETOOMANYREFS`, `ENOBUFS`, `EMFILE`…):
                // that request fails, the others go on.
                Err(e) if fd.is_some() && !peer_gone(&e) => {
                    *bytes = message(FAILED, *id, format!("socket not passed on: {e}").as_bytes());
                    *stream = None;
                }
                Err(_) => return,
            }
        }
        let reading = held.len() < HELPER_HELD;
        let mut events = 0;
        if reading {
            events |= libc::POLLIN;
        }
        if !outbox.is_empty() {
            events |= libc::POLLOUT;
        }
        let mut polled = [
            libc::pollfd {
                fd: socket.as_raw_fd(),
                events,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_r.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: a valid array of pollfd, its length given.
        if unsafe { libc::poll(polled.as_mut_ptr(), 2, -1) } < 0 {
            if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                continue;
            }
            return;
        }
        let revents = polled[0].revents;
        if revents & libc::POLLIN == 0 && revents & (libc::POLLHUP | libc::POLLERR) != 0 {
            // The forwarder is gone: nobody to answer.
            return;
        }
        while revents & libc::POLLIN != 0 && held.len() < HELPER_HELD {
            let read = match receive(socket.as_raw_fd(), &mut buffer, libc::MSG_DONTWAIT) {
                Ok((0, _)) => return,
                Ok((read, _)) => read,
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => return,
            };
            // A message without its id cannot be answered: the forwarder's deadline ends it.
            let Some((kind, id, rest)) = parse(&buffer[..read]) else {
                continue;
            };
            if kind == CANCEL {
                if let Some(cancelled) = held.get(&id) {
                    cancelled.store(true, Ordering::Relaxed);
                }
                continue;
            }
            let Some((deadline, text)) = rest.split_first_chunk::<8>() else {
                continue;
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            held.insert(id, cancelled.clone());
            let Ok(text) = std::str::from_utf8(text) else {
                outbox.push_back((id, message(REFUSED, id, b"unreadable request"), None));
                continue;
            };
            let job = Job {
                id,
                kind,
                text: text.to_owned(),
                deadline: u64::from_le_bytes(*deadline),
                cancelled,
            };
            if jobs.send(job).is_err() {
                return;
            }
        }
    }
}

/// The forwarder closed its end: nothing more can reach it.
fn peer_gone(error: &std::io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EPIPE | libc::ECONNRESET | libc::ENOTCONN)
    )
}

fn nonblocking(fd: RawFd) -> std::io::Result<()> {
    // SAFETY: plain syscalls on an open descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// One message of the pair: its first byte (a request's kind, an answer's code), the
/// id of the link it is for, then its text (a host, a port, a reason).
fn message(first: u8, id: u64, text: &[u8]) -> Vec<u8> {
    [&[first][..], &id.to_le_bytes(), text].concat()
}

/// A request for link `id`, answered by `deadline` (its link's) at the latest.
fn request(kind: u8, id: u64, deadline: Monotonic, text: &[u8]) -> Vec<u8> {
    message(kind, id, &[&deadline.to_le_bytes()[..], text].concat())
}

/// An instant on `CLOCK_MONOTONIC`, in nanoseconds: one clock for the forwarder and
/// the helper whatever their namespaces (the launcher makes no time namespace), carried
/// as is from one to the other, never converted on the way.
type Monotonic = u64;

fn monotonic_now() -> Monotonic {
    // SAFETY: a zeroed timespec, filled by the call.
    let mut now: libc::timespec = unsafe { std::mem::zeroed() };
    // SAFETY: plain syscall writing `now`.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// `wait` from now on.
fn after(wait: Duration) -> Monotonic {
    monotonic_now().saturating_add(wait.as_nanos() as u64)
}

/// What is left until `deadline`, zero once passed.
fn until(deadline: Monotonic) -> Duration {
    Duration::from_nanos(deadline.saturating_sub(monotonic_now()))
}

fn parse(message: &[u8]) -> Option<(u8, u64, &[u8])> {
    let (first, rest) = message.split_first()?;
    let (id, text) = rest.split_first_chunk::<8>()?;
    Some((*first, u64::from_le_bytes(*id), text))
}

fn answer(job: &Job, ports: &[u16]) -> Result<TcpStream, (u8, String)> {
    let refusal = |reason: String| (REFUSED, reason);
    let text = job.text.as_str();
    match job.kind {
        ASK_HOST => {
            let found = (text, HTTPS)
                .to_socket_addrs()
                .map_err(|e| (FAILED, format!("{text}: {e}")))?;
            // Read again at each request: an address the machine takes meanwhile counts.
            let own = host_addresses().map_err(|e| {
                (
                    FAILED,
                    format!("this machine's addresses are unreadable: {e}"),
                )
            })?;
            let allowed: Vec<SocketAddr> = found.filter(|a| !refused(a.ip(), &own)).collect();
            if allowed.is_empty() {
                return Err(refusal(format!("{text}: local address refused")));
            }
            connect(&allowed, job)
        }
        ASK_LOOPBACK => {
            let port = text
                .parse::<u16>()
                .ok()
                .filter(|port| ports.contains(port))
                .ok_or_else(|| refusal(format!("local port {text} not forwarded")))?;
            // The address it was declared for, never another service on `::1`.
            connect(
                &[SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)],
                job,
            )
        }
        _ => Err(refusal("unknown request".into())),
    }
}

/// The first of `addresses` that answers, each given at most [`CONNECT_TIMEOUT`] and
/// never past `job`'s deadline; none tried once `job` is over.
fn connect(addresses: &[SocketAddr], job: &Job) -> Result<TcpStream, (u8, String)> {
    let mut last = String::from("request dropped");
    for address in addresses {
        let left = until(job.deadline);
        if job.over() || left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT.min(left)) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = format!("{address}: {e}"),
        }
    }
    Err((FAILED, last))
}

/// An address the proxy never reaches: one of this machine (`own`, its interfaces'
/// addresses and broadcasts, in any IPv6 form of an IPv4 one), or any [`local`] one.
/// Other hosts of the local network stay reachable on port 443, as under Seatbelt
/// (`*:443`) and Landlock (ports only) for an engine without a loopback.
pub(crate) fn refused(ip: IpAddr, own: &[IpAddr]) -> bool {
    local(ip) || own.contains(&ip) || own.contains(&ip.to_canonical()) || {
        // IPv4-compatible (`::a.b.c.d`), which `to_canonical` leaves in IPv6.
        matches!(ip, IpAddr::V6(v6) if v6.to_ipv4().is_some_and(|v4| own.contains(&IpAddr::V4(v4))))
    }
}

/// An address of this machine or of its link whatever the machine: loopback,
/// link-local, unspecified, multicast, broadcast, and their IPv4-mapped or
/// IPv4-compatible IPv6 forms.
pub(crate) fn local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || v4.octets()[0] == 0
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || v6.segments()[0] & 0xffc0 == 0xfe80
                || v6.to_ipv4().is_some_and(|v4| local(IpAddr::V4(v4)))
        }
    }
}

/// The addresses of this machine's interfaces, and their IPv4 broadcasts.
fn host_addresses() -> std::io::Result<Vec<IpAddr>> {
    let mut list: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: fills `list`, freed below.
    if unsafe { libc::getifaddrs(&mut list) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    let mut found = Vec::new();
    let mut entry = list;
    // SAFETY: a list the kernel's answer filled, walked to its end, each address read
    // as the family it names.
    unsafe {
        while !entry.is_null() {
            let broadcast = (*entry).ifa_flags & libc::IFF_BROADCAST as libc::c_uint != 0;
            let mut addresses = vec![(*entry).ifa_addr];
            if broadcast {
                addresses.push((*entry).ifa_ifu);
            }
            for address in addresses.into_iter().filter(|a| !a.is_null()) {
                match (*address).sa_family as libc::c_int {
                    libc::AF_INET => {
                        let v4 = &*address.cast::<libc::sockaddr_in>();
                        found.push(IpAddr::V4(Ipv4Addr::from(u32::from_be(v4.sin_addr.s_addr))));
                    }
                    libc::AF_INET6 => {
                        let v6 = &*address.cast::<libc::sockaddr_in6>();
                        found.push(IpAddr::V6(Ipv6Addr::from(v6.sin6_addr.s6_addr)));
                    }
                    _ => {}
                }
            }
            entry = (*entry).ifa_next;
        }
        libc::freeifaddrs(list);
    }
    Ok(found)
}

/// Room for one descriptor's control message, aligned as `cmsghdr`.
type Control = [u64; 4];

/// One message, with `fd` passed along when given.
fn send(
    socket: &OwnedFd,
    bytes: &[u8],
    fd: Option<RawFd>,
    flags: libc::c_int,
) -> std::io::Result<()> {
    let mut control: Control = [0; 4];
    let mut iov = libc::iovec {
        iov_base: bytes.as_ptr() as *mut libc::c_void,
        iov_len: bytes.len(),
    };
    // SAFETY: a zeroed msghdr is valid; every pointer set below outlives the call.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iov;
    header.msg_iovlen = 1;
    if let Some(fd) = fd {
        let size = std::mem::size_of::<libc::c_int>() as libc::c_uint;
        header.msg_control = control.as_mut_ptr().cast();
        // SAFETY: CMSG_* compute sizes and walk the buffer given to the header, which
        // holds one control message of one descriptor.
        unsafe {
            header.msg_controllen = libc::CMSG_SPACE(size) as _;
            let message = libc::CMSG_FIRSTHDR(&header);
            (*message).cmsg_level = libc::SOL_SOCKET;
            (*message).cmsg_type = libc::SCM_RIGHTS;
            (*message).cmsg_len = libc::CMSG_LEN(size) as _;
            std::ptr::write_unaligned(libc::CMSG_DATA(message).cast::<libc::c_int>(), fd);
        }
    }
    loop {
        // SAFETY: a valid descriptor and message.
        if unsafe { libc::sendmsg(socket.as_raw_fd(), &header, flags | libc::MSG_NOSIGNAL) } >= 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

/// One message into `buffer`, and the descriptor it carried (close-on-exec).
fn receive(
    socket: RawFd,
    buffer: &mut [u8],
    flags: libc::c_int,
) -> std::io::Result<(usize, Option<OwnedFd>)> {
    let mut control: Control = [0; 4];
    let mut iov = libc::iovec {
        iov_base: buffer.as_mut_ptr().cast(),
        iov_len: buffer.len(),
    };
    // SAFETY: a zeroed msghdr is valid; every pointer set below outlives the call.
    let mut header: libc::msghdr = unsafe { std::mem::zeroed() };
    header.msg_iov = &mut iov;
    header.msg_iovlen = 1;
    header.msg_control = control.as_mut_ptr().cast();
    header.msg_controllen = std::mem::size_of::<Control>() as _;
    let read = loop {
        // SAFETY: a valid descriptor and message.
        let read = unsafe { libc::recvmsg(socket, &mut header, flags | libc::MSG_CMSG_CLOEXEC) };
        if read >= 0 {
            break read as usize;
        }
        let error = std::io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    };
    // SAFETY: CMSG_* walk the control buffer the kernel filled; a descriptor it
    // passed is owned by nobody else.
    let fd = unsafe {
        let message = libc::CMSG_FIRSTHDR(&header);
        (!message.is_null()
            && (*message).cmsg_level == libc::SOL_SOCKET
            && (*message).cmsg_type == libc::SCM_RIGHTS)
            .then(|| {
                let fd = std::ptr::read_unaligned(libc::CMSG_DATA(message).cast::<libc::c_int>());
                OwnedFd::from_raw_fd(fd)
            })
    };
    Ok((read, fd))
}

/// The host of `CONNECT host:443 HTTP/1.x`, or the status the proxy answers.
pub(crate) fn connect_target(header: &[u8]) -> Result<String, &'static str> {
    let text = std::str::from_utf8(header).map_err(|_| BAD_REQUEST)?;
    let line = text.split("\r\n").next().unwrap_or_default();
    let words: Vec<&str> = line.split(' ').collect();
    let [method, target, version] = words[..] else {
        return Err(BAD_REQUEST);
    };
    if !matches!(version, "HTTP/1.0" | "HTTP/1.1") {
        return Err(BAD_REQUEST);
    }
    if method != "CONNECT" {
        return Err(NOT_ALLOWED);
    }
    let (host, port) = match target.strip_prefix('[') {
        Some(bracketed) => bracketed.split_once("]:").ok_or(BAD_REQUEST)?,
        None => target
            .split_once(':')
            .filter(|(_, port)| !port.contains(':'))
            .ok_or(BAD_REQUEST)?,
    };
    let valid = |c: char| c.is_ascii_alphanumeric() || "-._:".contains(c);
    if host.is_empty() || host.len() > 253 || !host.chars().all(valid) {
        return Err(BAD_REQUEST);
    }
    if port != HTTPS.to_string() {
        return Err(FORBIDDEN);
    }
    Ok(host.to_owned())
}

/// Whether `bytes` open with the framing of a TLS ClientHello: a whole record header
/// of the handshake type (`0x16`), version 3.1 to 3.3 (the record version every TLS
/// 1.0 to 1.3 client hello carries) and a length a handshake record may have (1 to
/// 2^14 bytes: a ClientHello may be split over several records, RFC 8446 5.1, but
/// none is empty), then the ClientHello message type (`0x01`), the first byte of the
/// handshake whatever its first record holds; `None` until those six
/// bytes came. The framing only: the hello itself is not parsed, and nothing past it
/// is checked.
fn tls_start(bytes: &[u8]) -> Option<bool> {
    const HELLO: usize = 6;
    let expected = |index: usize, byte: u8| match index {
        0 => byte == 0x16,
        1 => byte == 0x03,
        2 => (0x01..=0x03).contains(&byte),
        5 => byte == 0x01,
        _ => true,
    };
    if !bytes
        .iter()
        .take(HELLO)
        .enumerate()
        .all(|(i, b)| expected(i, *b))
    {
        return Some(false);
    }
    if let [_, _, _, high, low, ..] = bytes {
        if !(1..=1 << 14).contains(&u16::from_be_bytes([*high, *low])) {
            return Some(false);
        }
    }
    (bytes.len() >= HELLO).then_some(true)
}

/// The first bytes of a ClientHello whose record holds `body` more bytes.
#[cfg(test)]
fn hello(body: u16) -> Vec<u8> {
    [&[0x16, 0x03, 0x01][..], &body.to_be_bytes(), &[0x01]].concat()
}

/// Where the CONNECT request in `buffer` ends (after its empty line), `Ok(None)` while
/// it may still come, `Err` once it cannot end within [`HEADER_LIMIT`] bytes, whatever
/// the buffer already holds.
fn header_end(buffer: &[u8]) -> Result<Option<usize>, ()> {
    let within = &buffer[..buffer.len().min(HEADER_LIMIT)];
    match within.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(end) => Ok(Some(end + 4)),
        None if buffer.len() >= HEADER_LIMIT => Err(()),
        None => Ok(None),
    }
}

fn status_answer(status: &str, reason: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{reason}",
        reason.len()
    )
    .into_bytes()
}

/// Waits for the first message of a lane's helper: ready, or the reason it is not.
/// Ready means its [`READY`] read, its end of the pair not hung up and, given its
/// `process` (a pidfd), that process still running: a helper that died once ready
/// (killed for memory, say) is not.
fn helper_ready(helper: &OwnedFd, process: Option<&OwnedFd>) -> Result<(), String> {
    let failed = |reason: &str| format!("sandbox network egress not started: {reason}");
    if !readable(helper.as_raw_fd(), READY_TIMEOUT) {
        return Err(failed("no answer"));
    }
    let mut buffer = [0u8; 512];
    match receive(helper.as_raw_fd(), &mut buffer, libc::MSG_DONTWAIT) {
        Ok((read, _)) => match parse(&buffer[..read]) {
            Some((READY, _, _)) => {
                let hung_up = revents(helper.as_raw_fd(), 0) & (libc::POLLHUP | libc::POLLERR);
                // A pidfd is readable once its process ended.
                let ended = process.is_some_and(|p| revents(p.as_raw_fd(), libc::POLLIN) != 0);
                match hung_up != 0 || ended {
                    true => Err(failed("stopped after saying it was ready")),
                    false => Ok(()),
                }
            }
            Some((NOT_READY, _, reason)) => Err(failed(&String::from_utf8_lossy(reason))),
            _ if read == 0 => Err(failed("stopped before it was ready")),
            _ => Err(failed("unexpected answer")),
        },
        Err(e) => Err(failed(&e.to_string())),
    }
}

/// What `fd` reports now for `events` (and for a hang-up or an error, always).
fn revents(fd: RawFd, events: libc::c_short) -> libc::c_short {
    let mut poll = libc::pollfd {
        fd,
        events,
        revents: 0,
    };
    // SAFETY: one valid pollfd, no wait.
    match unsafe { libc::poll(&mut poll, 1, 0) } {
        1 => poll.revents,
        _ => 0,
    }
}

/// [`readable`] with the lanes' own wait, for the init's tests.
#[cfg(test)]
pub(super) fn readable_for_test(fd: RawFd) -> bool {
    readable(fd, READY_TIMEOUT)
}

/// Whether `fd` has something to read (or its end) within `limit`.
fn readable(fd: RawFd, limit: Duration) -> bool {
    let mut poll = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = after(limit);
    loop {
        let wait = (until(deadline).as_millis() as libc::c_int).max(0);
        // SAFETY: one valid pollfd.
        match unsafe { libc::poll(&mut poll, 1, wait) } {
            1 => return true,
            0 => return false,
            // A stop for the launch (`run::stop_requested`): nothing more is waited for.
            _ if super::run::stop_requested().is_some() => return false,
            _ if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted => {}
            _ => return false,
        }
    }
}

/// Binds, in the namespace, the proxy on an ephemeral port of 127.0.0.1 and each
/// forwarded port, then forks one forwarder per [`Lane`]: the proxy's with `hosts`, the
/// forwarded ports' with `loopback` (their helper's ends); returns the proxy's port.
/// Called by the init, before the program.
pub(crate) fn start_forwarders(
    hosts: HelperEnd,
    loopback: Option<HelperEnd>,
    ports: &[u16],
) -> Result<u16, String> {
    let (forwarded, proxy) = bind_forwarders(ports, |port| {
        TcpListener::bind((Ipv4Addr::LOCALHOST, port))
            .map_err(|e| format!("sandbox local port {port}: {e}"))
    })?;
    let proxy_port = proxy.local_addr().map_err(|e| e.to_string())?.port();
    // Each lane ready (its helper's workers started, its forwarder confined with its
    // listeners) before the program starts, or the launch fails.
    helper_ready(&hosts.channel, Some(&hosts.process))?;
    start_forwarder(hosts.channel, vec![(proxy, None)])?;
    if let Some(loopback) = loopback {
        helper_ready(&loopback.channel, Some(&loopback.process))?;
        start_forwarder(loopback.channel, forwarded)?;
    }
    Ok(proxy_port)
}

type Listener = (TcpListener, Option<u16>);

fn bind_forwarders(
    ports: &[u16],
    bind: impl Fn(u16) -> Result<TcpListener, String>,
) -> Result<(Vec<Listener>, TcpListener), String> {
    let mut forwarded = Vec::new();
    for port in ports {
        forwarded.push((bind(*port)?, Some(*port)));
    }
    Ok((forwarded, bind(0)?))
}

/// Forks a forwarder owning `listeners` and `helper`, its helper's end; returns once
/// it is confined and about to serve, or why it is not.
fn start_forwarder(
    helper: OwnedFd,
    listeners: Vec<(TcpListener, Option<u16>)>,
) -> Result<(), String> {
    let failed = |reason: &str| format!("sandbox network relay not started: {reason}");
    let (ready_r, mut ready_w) = std::io::pipe().map_err(|e| failed(&e.to_string()))?;
    // SAFETY: the init has a single thread.
    match unsafe { libc::fork() } {
        -1 => Err(failed(&std::io::Error::last_os_error().to_string())),
        0 => {
            drop(ready_r);
            let mut keep: Vec<RawFd> = listeners.iter().map(|(l, _)| l.as_raw_fd()).collect();
            keep.push(helper.as_raw_fd());
            keep.push(ready_w.as_raw_fd());
            quiet(&open_fds(), &keep);
            // No file but the devices, no bind nor connect: it only accepts.
            let nothing = Plan {
                denied: vec!["/".into()],
                ..Plan::nothing(Services::None)
            };
            let confined = confine(&nothing);
            if let Err(reason) = confined {
                eprintln!("orcharness-kernel-sandbox-launch: network relay: {reason}");
                std::process::exit(SETUP_FAILED);
            }
            let forwarder = Forwarder::new(listeners, helper, LIMITS);
            if ready_w.write_all(&[1]).is_err() {
                std::process::exit(SETUP_FAILED);
            }
            drop(ready_w);
            forwarder.run()
        }
        _ => {
            drop(ready_w);
            let mut byte = [0u8; 1];
            match readable(ready_r.as_raw_fd(), READY_TIMEOUT)
                && (&ready_r).read(&mut byte).is_ok_and(|read| read == 1)
            {
                true => Ok(()),
                false => Err(failed("stopped before it was ready")),
            }
        }
    }
}

/// A connection accepted in the namespace and what it is joined to.
struct Link {
    client: TcpStream,
    upstream: Option<TcpStream>,
    /// A proxy connection still reading its CONNECT request.
    header: Option<Vec<u8>>,
    /// Through the proxy, which answers its status; a forwarded port answers nothing.
    proxied: bool,
    /// Client to upstream, and back.
    up: Vec<u8>,
    down: Vec<u8>,
    client_done: bool,
    upstream_done: bool,
    /// Dropped once `down` is written.
    closing: bool,
    broken: bool,
    /// Through the proxy, what the client sends stays here until it opens with a TLS
    /// handshake ([`tls_start`]); anything else ends the link.
    held: bool,
    /// Until it relays (its request read, the helper's answer, the TLS start through
    /// the proxy): cut once passed.
    deadline: Option<Monotonic>,
}

impl Link {
    fn new(client: TcpStream, proxied: bool, deadline: Monotonic) -> Self {
        Link {
            client,
            upstream: None,
            header: proxied.then(Vec::new),
            proxied,
            up: Vec::new(),
            down: Vec::new(),
            client_done: false,
            upstream_done: false,
            closing: false,
            broken: false,
            held: proxied,
            deadline: Some(deadline),
        }
    }

    fn refuse(&mut self, status: &str, reason: &str) {
        if self.proxied {
            self.down = status_answer(status, reason);
            self.closing = true;
        } else {
            self.broken = true;
        }
    }

    /// Half-closes each side whose other side ended and is written out; whether
    /// the link is over, which it is once its deadline passed before it relays.
    fn settle(&mut self, now: Monotonic) -> bool {
        if self.held && self.upstream.is_some() {
            match tls_start(&self.up) {
                Some(true) => self.held = false,
                Some(false) => self.broken = true,
                None if self.client_done => self.broken = true,
                None => {}
            }
        }
        // Expired before it relays, even if its answer came in the same wake-up.
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.broken = true;
        }
        if self.upstream.is_some() && !self.held {
            self.deadline = None;
        }
        if self.broken || (self.closing && self.down.is_empty()) {
            return true;
        }
        let Some(upstream) = &self.upstream else {
            return false;
        };
        if self.client_done && self.up.is_empty() {
            let _ = upstream.shutdown(Shutdown::Write);
        }
        if self.upstream_done && self.down.is_empty() {
            let _ = self.client.shutdown(Shutdown::Write);
        }
        self.client_done && self.upstream_done && self.up.is_empty() && self.down.is_empty()
    }
}

#[derive(Clone, Copy)]
enum Owner {
    Listener(usize),
    Helper,
    Client(u64),
    Upstream(u64),
}

struct Forwarder {
    /// The proxy (`None`), then each forwarded port.
    listeners: Vec<(TcpListener, Option<u16>)>,
    /// `None` once the helper is gone: every request then fails.
    helper: Option<OwnedFd>,
    /// Messages not taken by the helper yet, sent as it takes them, never waited for:
    /// a request with its link, or the cancel (`None`) of a request sent for a link
    /// forgotten since.
    outbox: VecDeque<(Option<u64>, Vec<u8>)>,
    /// The links waiting for the helper's answer, which comes in any order.
    pending: BTreeSet<u64>,
    links: BTreeMap<u64, Link>,
    next: u64,
    limits: Limits,
    /// Out of descriptors at the last `accept`: the listeners wait for one to free.
    starved: bool,
}

/// What the forwarder lets wait before relaying: how many connections at once (the
/// rest wait in the kernel's backlog), and for how long each.
#[derive(Clone, Copy)]
struct Limits {
    pending: usize,
    setup: Duration,
}

const LIMITS: Limits = Limits {
    pending: 64,
    setup: Duration::from_secs(30),
};

/// How long the listeners wait, out of descriptors, when no link may free one.
const STARVED_RETRY: Duration = Duration::from_secs(1);

impl Forwarder {
    fn new(listeners: Vec<(TcpListener, Option<u16>)>, helper: OwnedFd, limits: Limits) -> Self {
        for (listener, _) in &listeners {
            let _ = listener.set_nonblocking(true);
        }
        Forwarder {
            listeners,
            helper: Some(helper),
            outbox: VecDeque::new(),
            pending: BTreeSet::new(),
            links: BTreeMap::new(),
            next: 0,
            limits,
            starved: false,
        }
    }

    /// The links not relaying yet.
    fn waiting(&self) -> usize {
        self.links.values().filter(|l| l.deadline.is_some()).count()
    }

    /// How long `poll` may sleep: until the next deadline, or the next try at
    /// `accept` while out of descriptors; `-1` for ever.
    fn timeout(&self, now: Monotonic) -> libc::c_int {
        let retry = self
            .starved
            .then(|| now.saturating_add(STARVED_RETRY.as_nanos() as u64));
        let until = self
            .links
            .values()
            .filter_map(|l| l.deadline)
            .chain(retry)
            .min();
        until.map_or(-1, |until| {
            let wait = until.saturating_sub(now) / 1_000_000 + 1;
            wait.min(libc::c_int::MAX as u64) as libc::c_int
        })
    }

    fn run(mut self) -> ! {
        loop {
            let (mut polled, owners) = self.interests();
            let timeout = self.timeout(monotonic_now());
            // SAFETY: a valid array of pollfd, its length given.
            let ready = unsafe { libc::poll(polled.as_mut_ptr(), polled.len() as _, timeout) };
            if ready == 0 {
                self.starved = false;
            }
            if ready < 0 {
                if std::io::Error::last_os_error().kind() == ErrorKind::Interrupted {
                    continue;
                }
                std::process::exit(SETUP_FAILED);
            }
            for (poll, owner) in polled.iter().zip(owners) {
                if poll.revents != 0 {
                    self.handle(owner, poll.revents);
                }
            }
            let mut over = Vec::new();
            let now = monotonic_now();
            self.links.retain(|id, link| {
                let done = link.settle(now);
                if done {
                    over.push(*id);
                }
                !done
            });
            if !over.is_empty() {
                // Descriptors freed: the listeners try again.
                self.starved = false;
                for id in over {
                    self.forget(id);
                }
                self.flush();
            }
        }
    }

    fn interests(&self) -> (Vec<libc::pollfd>, Vec<Owner>) {
        let mut polled = Vec::new();
        let mut owners = Vec::new();
        // A socket with nothing awaited is left out (a negative descriptor): a hang-up
        // it reports would wake the loop for nothing. A client waiting for the helper
        // stays in (`watched`): its hang-up or reset is what is awaited.
        let mut add = |fd: RawFd, events: libc::c_short, owner: Owner, watched: bool| {
            polled.push(libc::pollfd {
                fd: if events == 0 && !watched { -1 } else { fd },
                events,
                revents: 0,
            });
            owners.push(owner);
        };
        // Full, or out of descriptors: new connections wait in the backlog, never
        // waking the loop for an `accept` that cannot take them.
        let accepting = !self.starved && self.waiting() < self.limits.pending;
        for (index, (listener, _)) in self.listeners.iter().enumerate() {
            let events = if accepting { libc::POLLIN } else { 0 };
            add(listener.as_raw_fd(), events, Owner::Listener(index), false);
        }
        if let Some(helper) = &self.helper {
            let mut events = libc::POLLIN;
            if !self.outbox.is_empty() {
                events |= libc::POLLOUT;
            }
            add(helper.as_raw_fd(), events, Owner::Helper, false);
        }
        for (id, link) in &self.links {
            let mut events = 0;
            let piping = link.upstream.is_some() && !link.client_done && link.up.len() < BUFFER;
            if link.header.is_some() || piping {
                events |= libc::POLLIN;
            }
            if !link.down.is_empty() {
                events |= libc::POLLOUT;
            }
            // Waiting for the helper: a client that leaves (its reset, its hang-up, its
            // end of stream through the proxy, whose request is complete) frees its place
            // and cancels its request at once.
            let waiting =
                link.header.is_none() && link.upstream.is_none() && !link.closing && !link.broken;
            if waiting && link.proxied {
                events |= libc::POLLRDHUP;
            }
            add(link.client.as_raw_fd(), events, Owner::Client(*id), waiting);
            if let Some(upstream) = &link.upstream {
                let mut events = 0;
                // Nothing of the server reaches the client before its ClientHello passed.
                if !link.upstream_done && link.down.len() < BUFFER && !link.held {
                    events |= libc::POLLIN;
                }
                if !link.up.is_empty() && !link.held {
                    events |= libc::POLLOUT;
                }
                add(upstream.as_raw_fd(), events, Owner::Upstream(*id), false);
            }
        }
        (polled, owners)
    }

    fn handle(&mut self, owner: Owner, revents: libc::c_short) {
        match owner {
            Owner::Listener(index) => self.accept(index),
            Owner::Helper => {
                if revents & libc::POLLOUT != 0 {
                    self.flush();
                }
                self.answers();
            }
            Owner::Client(id) => self.client(id, revents),
            Owner::Upstream(id) => {
                if let Some(link) = self.links.get_mut(&id) {
                    upstream(link, revents);
                }
            }
        }
    }

    fn accept(&mut self, index: usize) {
        let port = self.listeners[index].1;
        while self.waiting() < self.limits.pending {
            let client = match self.listeners[index].0.accept() {
                Ok((client, _)) => client,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => {
                    let starved = [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM];
                    self.starved = e.raw_os_error().is_some_and(|e| starved.contains(&e));
                    return;
                }
            };
            if client.set_nonblocking(true).is_err() {
                continue;
            }
            let id = self.next;
            self.next += 1;
            let deadline = after(self.limits.setup);
            self.links
                .insert(id, Link::new(client, port.is_none(), deadline));
            if let Some(port) = port {
                self.ask(id, ASK_LOOPBACK, &port.to_string());
            }
        }
    }

    /// Asks the helper for a socket for link `id`, within the link's time left; its
    /// answer comes in any order.
    fn ask(&mut self, id: u64, kind: u8, text: &str) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        if self.helper.is_none() {
            link.refuse(BAD_GATEWAY, "sandbox network egress stopped");
            return;
        }
        let deadline = link.deadline.unwrap_or_else(|| after(self.limits.setup));
        self.outbox
            .push_back((Some(id), request(kind, id, deadline, text.as_bytes())));
        self.pending.insert(id);
        self.flush();
    }

    /// Link `id` is gone: its request is dropped if still here, cancelled in the
    /// helper if sent, so that no worker of the helper stays on it.
    fn forget(&mut self, id: u64) {
        if !self.pending.remove(&id) {
            return;
        }
        match self.outbox.iter().position(|(link, _)| *link == Some(id)) {
            Some(queued) => {
                self.outbox.remove(queued);
            }
            None if self.helper.is_some() => {
                self.outbox.push_back((None, message(CANCEL, id, b"")));
            }
            None => {}
        }
    }

    /// Sends what the helper takes now, without waiting.
    fn flush(&mut self) {
        while let (Some(helper), Some((_, request))) = (&self.helper, self.outbox.front()) {
            match send(helper, request, None, libc::MSG_DONTWAIT) {
                Ok(()) => {
                    self.outbox.pop_front();
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return self.helper_gone(),
            }
        }
    }

    fn helper_gone(&mut self) {
        self.helper = None;
        self.outbox.clear();
        for id in std::mem::take(&mut self.pending) {
            if let Some(link) = self.links.get_mut(&id) {
                link.refuse(BAD_GATEWAY, "sandbox network egress stopped");
            }
        }
    }

    fn answers(&mut self) {
        let mut buffer = [0u8; 1024];
        loop {
            let Some(helper) = &self.helper else {
                return;
            };
            let (read, fd) = match receive(helper.as_raw_fd(), &mut buffer, libc::MSG_DONTWAIT) {
                Ok((0, _)) => return self.helper_gone(),
                Ok(received) => received,
                Err(e) if e.kind() == ErrorKind::WouldBlock => return,
                Err(_) => return self.helper_gone(),
            };
            let Some((code, id, reason)) = parse(&buffer[..read]) else {
                continue;
            };
            // Its client left meanwhile: the socket is dropped.
            if !self.pending.remove(&id) {
                continue;
            }
            let Some(link) = self.links.get_mut(&id) else {
                continue;
            };
            let reason = String::from_utf8_lossy(reason);
            match (code, fd) {
                (CONNECTED, Some(fd)) => {
                    let stream = TcpStream::from(fd);
                    if stream.set_nonblocking(true).is_err() {
                        link.broken = true;
                        continue;
                    }
                    if link.proxied {
                        link.down = ESTABLISHED.to_vec();
                    }
                    link.upstream = Some(stream);
                }
                // Its socket did not fit in this table (`MSG_CTRUNC`): the kernel closed it.
                (CONNECTED, None) => {
                    link.refuse(BAD_GATEWAY, "network egress socket lost on the way")
                }
                (REFUSED, _) => link.refuse(FORBIDDEN, &reason),
                _ => link.refuse(BAD_GATEWAY, &reason),
            }
        }
    }

    fn client(&mut self, id: u64, revents: libc::c_short) {
        let Some(link) = self.links.get_mut(&id) else {
            return;
        };
        if revents & libc::POLLOUT != 0 && write_out(&mut link.client, &mut link.down).is_err() {
            link.broken = true;
            return;
        }
        let gone = libc::POLLHUP | libc::POLLERR | libc::POLLRDHUP;
        if revents & (libc::POLLIN | gone) == 0 {
            return;
        }
        let Some(header) = &mut link.header else {
            if link.upstream.is_some() && !link.client_done {
                match read_in(&mut link.client, &mut link.up) {
                    Ok(true) => link.client_done = true,
                    Ok(false) => {}
                    Err(_) => link.broken = true,
                }
            } else if revents & gone != 0 {
                link.broken = true;
            }
            return;
        };
        match read_in(&mut link.client, header) {
            Ok(false) => {}
            Ok(true) | Err(_) => {
                link.broken = true;
                return;
            }
        }
        let end = match header_end(header) {
            Ok(Some(end)) => end,
            Ok(None) => return,
            Err(()) => {
                link.header = None;
                link.refuse(BAD_REQUEST, "CONNECT request too long");
                return;
            }
        };
        let rest = header.split_off(end);
        let target = connect_target(header);
        link.header = None;
        link.up = rest;
        match target {
            Ok(host) => self.ask(id, ASK_HOST, &host),
            Err(status) => link.refuse(status, "only CONNECT to port 443 passes"),
        }
    }
}

fn upstream(link: &mut Link, revents: libc::c_short) {
    let Some(upstream) = &mut link.upstream else {
        return;
    };
    if revents & libc::POLLOUT != 0 && !link.held && write_out(upstream, &mut link.up).is_err() {
        link.broken = true;
        return;
    }
    if revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 && !link.upstream_done {
        match read_in(upstream, &mut link.down) {
            Ok(true) => link.upstream_done = true,
            Ok(false) => {}
            Err(_) => link.broken = true,
        }
    }
}

/// Reads what is there into `buffer`, up to [`BUFFER`]; `true` at the end of the stream.
fn read_in(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> std::io::Result<bool> {
    let mut chunk = [0u8; 16 * 1024];
    while buffer.len() < BUFFER.max(HEADER_LIMIT + 1) {
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(true),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(false)
}

/// Writes what `buffer` holds and the stream takes now.
fn write_out(stream: &mut TcpStream, buffer: &mut Vec<u8>) -> std::io::Result<()> {
    while !buffer.is_empty() {
        match stream.write(buffer) {
            Ok(written) => {
                buffer.drain(..written);
            }
            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn forwarded_ports_are_reserved_before_the_proxy_chooses_one() {
        let local = |port| TcpListener::bind((Ipv4Addr::LOCALHOST, port));
        let candidate = local(0).unwrap().local_addr().unwrap().port();
        let calls = std::cell::RefCell::new(Vec::new());
        let (forwarded, proxy) = bind_forwarders(&[candidate], |port| {
            calls.borrow_mut().push(port);
            local(port).map_err(|error| error.to_string())
        })
        .unwrap();
        assert_eq!(*calls.borrow(), [candidate, 0]);
        assert_eq!(forwarded[0].0.local_addr().unwrap().port(), candidate);
        assert_ne!(proxy.local_addr().unwrap().port(), candidate);
    }

    use super::*;
    use std::time::Instant;

    /// [`serve`] with the hosts' helper's workers.
    fn serve_hosts(socket: &OwnedFd, answer: Arc<Answer>) {
        serve(socket, answer, WORKERS)
    }

    #[test]
    fn only_connect_to_port_443_passes_the_proxy() {
        let target = |request: &str| connect_target(request.as_bytes());
        assert_eq!(
            target("CONNECT api.example.com:443 HTTP/1.1\r\nHost: x\r\n\r\n").unwrap(),
            "api.example.com"
        );
        assert_eq!(
            target("CONNECT [2001:db8::1]:443 HTTP/1.1\r\n\r\n").unwrap(),
            "2001:db8::1"
        );
        assert_eq!(
            target("CONNECT example.com:80 HTTP/1.1\r\n\r\n"),
            Err(FORBIDDEN)
        );
        assert_eq!(
            target("GET http://example.com/ HTTP/1.1\r\n\r\n"),
            Err(NOT_ALLOWED)
        );
        for bad in [
            "CONNECT example.com HTTP/1.1\r\n\r\n",
            "CONNECT a@b:443 HTTP/1.1\r\n\r\n",
            "CONNECT :443 HTTP/1.1\r\n\r\n",
            "CONNECT ::1:443 HTTP/1.1\r\n\r\n",
            "CONNECT example.com:443 SPDY\r\n\r\n",
            "CONNECT  example.com:443 HTTP/1.1\r\n\r\n",
            "CONNECT example.com:443 HTTP/1.x\r\n\r\n",
            "CONNECT example.com:443 HTTP/1.1junk\r\n\r\n",
            "CONNECT example.com:443 HTTP/1.\r\n\r\n",
        ] {
            assert_eq!(target(bad), Err(BAD_REQUEST), "{bad}");
        }
    }

    /// The limit holds on the whole request, even when its end already sits in the
    /// buffer past it.
    #[test]
    fn a_connect_request_longer_than_the_limit_is_refused() {
        let start = b"CONNECT example.com:443 HTTP/1.1\r\nHost: x\r\n\r\n";
        assert_eq!(header_end(start), Ok(Some(start.len())));
        assert_eq!(header_end(&start[..20]), Ok(None));
        let mut long = b"CONNECT example.com:443 HTTP/1.1\r\nX: ".to_vec();
        long.resize(HEADER_LIMIT + 100, b'a');
        long.extend_from_slice(b"\r\n\r\n");
        assert_eq!(header_end(&long), Err(()));
        assert_eq!(header_end(&long[..HEADER_LIMIT]), Err(()));
        assert_eq!(header_end(&long[..HEADER_LIMIT - 1]), Ok(None));
    }

    #[test]
    fn local_addresses_are_never_reached_through_the_proxy() {
        for local_ip in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "0.1.2.3",
            "169.254.169.254",
            "::1",
            "::",
            "fe80::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::127.0.0.1",
            "224.0.0.1",
            "255.255.255.255",
            "ff02::1",
            "::ffff:224.0.0.1",
        ] {
            assert!(local(local_ip.parse().unwrap()), "{local_ip}");
        }
        for remote in [
            "93.184.216.34",
            "10.0.0.1",
            "2001:db8::1",
            "::ffff:93.184.216.34",
        ] {
            assert!(!local(remote.parse().unwrap()), "{remote}");
        }
    }

    /// A forwarded port of 127.0.0.1 never lands on another service listening on `::1`.
    /// An address of this machine, on any of its interfaces, is refused like its
    /// loopback, in each IPv6 form of it; another host of its network is not.
    #[test]
    fn the_machines_own_addresses_are_never_reached_through_the_proxy() {
        let own: Vec<IpAddr> = ["192.168.1.10", "192.168.1.255", "2001:db8::10"]
            .map(|ip| ip.parse().unwrap())
            .into();
        for ip in [
            "192.168.1.10",
            "192.168.1.255",
            "::ffff:192.168.1.10",
            "::192.168.1.10",
            "2001:db8::10",
        ] {
            assert!(refused(ip.parse().unwrap(), &own), "{ip}");
        }
        for ip in ["192.168.1.11", "10.0.0.1", "2001:db8::11", "93.184.216.34"] {
            assert!(!refused(ip.parse().unwrap(), &own), "{ip}");
        }
        // This machine's real interfaces, loopback included.
        let real = host_addresses().unwrap();
        assert!(real.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)), "{real:?}");
        for ip in &real {
            assert!(refused(*ip, &real), "{ip}");
        }
    }

    #[test]
    fn a_forwarded_port_reaches_127_0_0_1_only() {
        let Ok(v6) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) else {
            return crate::testing::skip("no IPv6 on the loopback");
        };
        let port = v6.local_addr().unwrap().port();
        if TcpStream::connect((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return crate::testing::skip("port also taken on 127.0.0.1");
        }
        assert!(answer(&job(ASK_LOOPBACK, &port.to_string()), &[port]).is_err());
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = v4.local_addr().unwrap().port();
        assert!(answer(&job(ASK_LOOPBACK, &port.to_string()), &[port]).is_ok());
    }

    #[test]
    fn a_socket_crosses_the_pair_with_its_message() {
        let (ours, theirs) = socket_pair().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        send(&theirs, &[CONNECTED], Some(stream.as_raw_fd()), 0).unwrap();
        send(&theirs, &[REFUSED, b'x'], None, 0).unwrap();
        let mut buffer = [0u8; 16];
        let (read, fd) = receive(ours.as_raw_fd(), &mut buffer, 0).unwrap();
        assert_eq!((read, buffer[0]), (1, CONNECTED));
        let mut passed = TcpStream::from(fd.unwrap());
        passed.write_all(b"ok").unwrap();
        let (mut accepted, _) = listener.accept().unwrap();
        let mut two = [0u8; 2];
        accepted.read_exact(&mut two).unwrap();
        assert_eq!(&two, b"ok");
        let (read, fd) = receive(ours.as_raw_fd(), &mut buffer, 0).unwrap();
        assert_eq!(
            (&buffer[..read], fd.is_none()),
            (&[REFUSED, b'x'][..], true)
        );
    }

    /// A request of `kind` for `text`, with a minute to go.
    fn job(kind: u8, text: &str) -> Job {
        Job {
            id: 0,
            kind,
            text: text.into(),
            deadline: after(Duration::from_secs(60)),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Sends the helper a request with a minute to go.
    fn ask(socket: &OwnedFd, kind: u8, id: u64, text: &str) {
        let bytes = request(kind, id, after(Duration::from_secs(60)), text.as_bytes());
        send(socket, &bytes, None, 0).unwrap();
    }

    /// Code and id of an answer.
    fn answered(answer: &[u8]) -> Option<(u8, u64)> {
        parse(answer).map(|(code, id, _)| (code, id))
    }

    /// A helper on its own thread whose hosts never answer (until their request is
    /// over) but `fast.example`, and whose forwarded ports connect to `local`.
    fn stuck_helper(local: SocketAddr) -> OwnedFd {
        let (ours, theirs) = socket_pair().unwrap();
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(move |job: &Job| {
                    if job.kind == ASK_HOST && job.text != "fast.example" {
                        while !job.over() {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        return Err((FAILED, "unreachable".into()));
                    }
                    TcpStream::connect(local).map_err(|e| (FAILED, e.to_string()))
                }),
            )
        });
        ours
    }

    /// The lanes share nothing: with the CONNECT lane full everywhere (256 requests
    /// held by its helper, every worker stuck, 64 connections waiting in its forwarder,
    /// more in its backlog), a forwarded port still answers at once, through its own
    /// forwarder's listener and its own helper.
    #[test]
    fn a_full_connect_lane_never_delays_a_forwarded_port() {
        // The CONNECT lane: a helper whose hosts never answer, filled to its limit.
        let (hosts_end, theirs) = socket_pair().unwrap();
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(|job: &Job| {
                    while !job.over() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err((FAILED, "unreachable".into()))
                }),
            )
        });
        helper_ready(&hosts_end, None).unwrap();
        for id in 0..HELPER_HELD as u64 {
            ask(&hosts_end, ASK_HOST, 1_000_000 + id, "unreachable.example");
        }
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let proxy_at = proxy.local_addr().unwrap();
        let hosts = Forwarder::new(vec![(proxy, None)], hosts_end, LIMITS);
        std::thread::spawn(move || hosts.run());
        let waiting: Vec<TcpStream> = (0..LIMITS.pending + 16)
            .map(|i| proxied(proxy_at, &format!("n{i}.example")))
            .collect();
        // The forwarded ports' lane, as the launcher wires it.
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in server.incoming().flatten() {
                let _ = stream.write_all(b"pong");
            }
        });
        let (loopback_end, theirs) = socket_pair().unwrap();
        std::thread::spawn(move || {
            let (answer, workers) = Lane::Loopback.helper(vec![target]);
            serve(&theirs, answer, workers)
        });
        helper_ready(&loopback_end, None).unwrap();
        let forwarded = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let forwarded_at = forwarded.local_addr().unwrap();
        let loopback = Forwarder::new(vec![(forwarded, Some(target))], loopback_end, LIMITS);
        std::thread::spawn(move || loopback.run());
        std::thread::sleep(Duration::from_millis(200));
        let started = Instant::now();
        let mut client = TcpStream::connect(forwarded_at).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut pong = [0u8; 4];
        client
            .read_exact(&mut pong)
            .expect("the forwarded port waited");
        assert_eq!(&pong, b"pong");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "{:?}",
            started.elapsed()
        );
        // The CONNECT lane is indeed full: one more is not even read.
        let mut late = proxied(proxy_at, "late.example");
        late.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        assert!(late.read(&mut [0u8; 1]).is_err());
        drop(waiting);
    }

    /// A cancelled request frees its worker: the next host is answered at once.
    #[test]
    fn a_cancelled_request_frees_its_worker() {
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let helper = stuck_helper(local.local_addr().unwrap());
        for id in 0..WORKERS as u64 + 4 {
            ask(&helper, ASK_HOST, id, "unreachable.example");
        }
        std::thread::sleep(Duration::from_millis(100));
        for id in 0..WORKERS as u64 + 4 {
            send(&helper, &message(CANCEL, id, b""), None, 0).unwrap();
        }
        ask(&helper, ASK_HOST, 100, "fast.example");
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let (answer, _) =
                wait_message(&helper, left).expect("still held by cancelled requests");
            if answered(&answer) == Some((CONNECTED, 100)) {
                break;
            }
        }
    }

    /// A request carries its link's time left, and the helper gives up at that point.
    #[test]
    fn a_request_ends_with_its_links_time() {
        let local = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let helper = stuck_helper(local.local_addr().unwrap());
        let bytes = request(
            ASK_HOST,
            7,
            after(Duration::from_millis(200)),
            b"unreachable.example",
        );
        send(&helper, &bytes, None, 0).unwrap();
        let (answer, _) =
            wait_message(&helper, Duration::from_secs(2)).expect("held past its time");
        assert_eq!(answered(&answer), Some((FAILED, 7)));
        // A connection attempt is cut at the deadline too (TEST-NET, never routed).
        let mut late = job(ASK_HOST, "192.0.2.1");
        late.deadline = after(Duration::from_millis(300));
        let started = Instant::now();
        assert!(connect(&["192.0.2.1:443".parse().unwrap()], &late).is_err());
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    /// The forwarder cancels in the helper the request of a link it forgets.
    #[test]
    fn a_forgotten_link_is_cancelled_in_the_helper() {
        let (proxy, helper) = forwarder_with(Limits {
            pending: 64,
            setup: Duration::from_millis(300),
        });
        let _client = proxied(proxy, "slow.example");
        let (asked, _) = wait_message(&helper, Duration::from_secs(2)).expect("no request");
        let (kind, id, rest) = parse(&asked).unwrap();
        assert_eq!(kind, ASK_HOST);
        let deadline = u64::from_le_bytes(*rest.first_chunk::<8>().unwrap());
        assert!(deadline <= monotonic_now() + 300_000_000, "{deadline}");
        let (cancel, _) = wait_message(&helper, Duration::from_secs(2)).expect("no cancel");
        assert_eq!(
            parse(&cancel).map(|(kind, id, _)| (kind, id)),
            Some((CANCEL, id))
        );
    }

    /// Waits up to `limit` for one message on `socket`.
    /// A helper's [`READY`] is skipped: its answers are what the tests read.
    fn wait_message(socket: &OwnedFd, limit: Duration) -> Option<(Vec<u8>, Option<OwnedFd>)> {
        let deadline = after(limit);
        loop {
            if !readable(socket.as_raw_fd(), until(deadline)) {
                return None;
            }
            let mut buffer = [0u8; 1024];
            let (read, fd) = receive(socket.as_raw_fd(), &mut buffer, 0).ok()?;
            if read == 0 || buffer[0] != READY {
                return Some((buffer[..read].to_vec(), fd));
            }
        }
    }

    /// A slow name holds back none of the other requests, whose answers come first.
    #[test]
    fn a_slow_answer_holds_back_no_other_request() {
        let (ours, theirs) = socket_pair().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(move |job: &Job| {
                    if job.text == "slow.example" {
                        std::thread::sleep(Duration::from_secs(2));
                        return Err((FAILED, "lent".into()));
                    }
                    TcpStream::connect(address).map_err(|e| (FAILED, e.to_string()))
                }),
            )
        });
        ask(&ours, ASK_HOST, 1, "slow.example");
        ask(&ours, ASK_HOST, 2, "fast.example");
        let (first, fd) = wait_message(&ours, Duration::from_secs(1)).expect("no answer");
        assert_eq!(
            parse(&first).map(|(code, id, _)| (code, id)),
            Some((CONNECTED, 2))
        );
        assert!(fd.is_some());
        let (second, _) = wait_message(&ours, Duration::from_secs(5)).expect("no answer");
        assert_eq!(
            parse(&second).map(|(code, id, _)| (code, id)),
            Some((FAILED, 1))
        );
    }

    /// A proxy connection through the forwarder: CONNECT, then its status line read.
    fn proxied(proxy: SocketAddr, host: &str) -> TcpStream {
        let mut client = TcpStream::connect(proxy).unwrap();
        write!(
            client,
            "CONNECT {host}:443 HTTP/1.1\r\nHost: {host}\r\n\r\n"
        )
        .unwrap();
        client
    }

    /// The helper's side: answers the next request with a socket to `upstream`.
    fn answer_with(helper: &OwnedFd, upstream: SocketAddr) {
        let (request, _) = wait_message(helper, Duration::from_secs(5)).expect("no request");
        let (_, id, _) = parse(&request).unwrap();
        let stream = TcpStream::connect(upstream).unwrap();
        send(
            helper,
            &message(CONNECTED, id, b""),
            Some(stream.as_raw_fd()),
            0,
        )
        .unwrap();
    }

    /// Echoes each connection it accepts.
    fn echo() -> SocketAddr {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut reading = stream.try_clone().unwrap();
                    let _ = std::io::copy(&mut reading, &mut &stream);
                });
            }
        });
        address
    }

    /// A forwarder on its own thread with a proxy on 127.0.0.1, and the helper's end.
    fn forwarder() -> (SocketAddr, OwnedFd) {
        forwarder_with(LIMITS)
    }

    fn forwarder_with(limits: Limits) -> (SocketAddr, OwnedFd) {
        let (ours, helper) = socket_pair().unwrap();
        // The smallest queue towards the helper: a few requests fill it.
        let size: libc::c_int = 1;
        // SAFETY: an int option on an open socket.
        unsafe {
            libc::setsockopt(
                ours.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = proxy.local_addr().unwrap();
        let forwarder = Forwarder::new(vec![(proxy, None)], ours, limits);
        std::thread::spawn(move || forwarder.run());
        (address, helper)
    }

    /// Reads the proxy's status line and the rest of its answer's head.
    fn status(client: &mut TcpStream) -> String {
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && client.read(&mut byte).unwrap_or(0) == 1 {
            head.push(byte[0]);
        }
        String::from_utf8_lossy(&head)
            .lines()
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    /// The helper stops taking requests (a resolver stuck, its queue full): the tunnels
    /// already open keep relaying, the requests wait in the forwarder.
    #[test]
    fn a_stalled_helper_never_holds_back_the_established_tunnels() {
        let (proxy, helper) = forwarder();
        let upstream = echo();
        let mut tunnel = proxied(proxy, "one.example");
        answer_with(&helper, upstream);
        assert_eq!(status(&mut tunnel), "HTTP/1.1 200 Connection established");
        tunnel
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut echoed = [0u8; 6];
        tunnel.write_all(&hello(512)).unwrap();
        tunnel.read_exact(&mut echoed).unwrap();
        // The helper reads nothing more: its queue fills, then the forwarder's.
        let waiting: Vec<TcpStream> = (0..60)
            .map(|i| proxied(proxy, &format!("n{i}.example")))
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        tunnel.write_all(b"again").unwrap();
        let mut again = [0u8; 5];
        tunnel
            .read_exact(&mut again)
            .expect("the tunnel stopped relaying");
        assert_eq!(&again, b"again");
        drop(waiting);
    }

    /// Past its limit of connections waiting, the forwarder leaves new ones in the
    /// backlog until one of them ends.
    #[test]
    fn connections_past_the_limit_wait_in_the_backlog() {
        let (proxy, _helper) = forwarder_with(Limits {
            pending: 2,
            setup: Duration::from_secs(30),
        });
        let first = TcpStream::connect(proxy).unwrap();
        let _second = TcpStream::connect(proxy).unwrap();
        std::thread::sleep(Duration::from_millis(100));
        let mut third = TcpStream::connect(proxy).unwrap();
        third.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        third
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut byte = [0u8; 1];
        assert!(third.read(&mut byte).is_err(), "served past the limit");
        drop(first);
        third
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert_eq!(status(&mut third), "HTTP/1.1 405 Method Not Allowed");
    }

    /// A connection that does not finish its request, or whose answer does not come,
    /// is cut at its deadline.
    #[test]
    fn a_connection_that_does_not_set_up_in_time_is_cut() {
        let (proxy, _helper) = forwarder_with(Limits {
            pending: 64,
            setup: Duration::from_millis(200),
        });
        let mut silent = TcpStream::connect(proxy).unwrap();
        // The helper never answers this one.
        let mut unanswered = proxied(proxy, "slow.example");
        for client in [&mut silent, &mut unanswered] {
            client
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut byte = [0u8; 1];
            assert_eq!(client.read(&mut byte).unwrap(), 0);
        }
    }

    /// The process's CPU time, in clock ticks.
    fn cpu_ticks(pid: libc::pid_t) -> u64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        let fields: Vec<&str> = stat
            .rsplit(')')
            .next()
            .unwrap()
            .split_whitespace()
            .collect();
        fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
    }

    /// Out of descriptors, the forwarder stops polling its listener instead of spinning
    /// on an `accept` that fails, and takes connections again once one frees.
    #[test]
    fn out_of_descriptors_the_forwarder_waits_instead_of_spinning() {
        let (ours, _helper) = socket_pair().unwrap();
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = proxy.local_addr().unwrap();
        let child = super::super::run::fork_for_test();
        if child == 0 {
            // Nothing of the other tests' sockets kept (their resets would wait for it).
            quiet(&open_fds(), &[proxy.as_raw_fd(), ours.as_raw_fd()]);
            // Every free descriptor taken but three.
            let mut taken = Vec::new();
            // SAFETY: plain syscalls.
            while let fd @ 0.. = unsafe { libc::dup(0) } {
                taken.push(fd);
            }
            for fd in taken.iter().rev().take(3) {
                // SAFETY: a descriptor duplicated above.
                unsafe { libc::close(*fd) };
            }
            Forwarder::new(vec![(proxy, None)], ours, LIMITS).run();
        }
        let clients: Vec<TcpStream> = (0..10)
            .map(|_| TcpStream::connect(address).unwrap())
            .collect();
        std::thread::sleep(Duration::from_millis(300));
        let before = cpu_ticks(child);
        std::thread::sleep(Duration::from_secs(1));
        let spent = cpu_ticks(child) - before;
        drop(clients);
        let mut late = TcpStream::connect(address).unwrap();
        late.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        late.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let answer = status(&mut late);
        // SAFETY: plain syscalls on our own child.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert!(spent < 20, "{spent} ticks in one second");
        assert_eq!(answer, "HTTP/1.1 405 Method Not Allowed");
    }

    #[test]
    fn only_a_tls_handshake_opens_a_tunnel() {
        // Not enough yet, even three valid bytes.
        for partial in [
            &b""[..],
            b"\x16\x03",
            b"\x16\x03\x01",
            b"\x16\x03\x03\x02\x00",
        ] {
            assert_eq!(tls_start(partial), None, "{partial:?}");
        }
        for valid in [
            [&b"\x16\x03\x01\x02\x00\x01"[..], b"rest"].concat(),
            b"\x16\x03\x03\x00\x04\x01".to_vec(),
            b"\x16\x03\x02\x40\x00\x01".to_vec(),
            // A ClientHello split over records, its first one of 1 to 3 bytes.
            b"\x16\x03\x01\x00\x01\x01".to_vec(),
            b"\x16\x03\x03\x00\x03\x01\x00\x02".to_vec(),
        ] {
            assert_eq!(tls_start(&valid), Some(true), "{valid:?}");
        }
        for other in [
            &b"GET / HTTP/1.1"[..],
            b"\x16\x03\x04",
            b"\x16\x02",
            b"\x17\x03\x03",
            b"SSH-2.0",
            // Three valid bytes, then garbage: a length no record has.
            b"\x16\x03\x01garbage",
            // An empty handshake record (RFC 8446 5.1 forbids it).
            b"\x16\x03\x01\x00\x00\x01",
            b"\x16\x03\x01\x40\x01\x01",
            // A whole header, then another handshake message than a ClientHello.
            b"\x16\x03\x01\x02\x00\x02",
        ] {
            assert_eq!(tls_start(other), Some(false), "{other:?}");
        }
    }

    /// Plain HTTP after CONNECT never reaches the server: the tunnel closes.
    #[test]
    fn plain_http_after_connect_is_closed_before_the_server() {
        let (proxy, helper) = forwarder();
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = server.local_addr().unwrap();
        let received = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut got = Vec::new();
            let _ = stream.read_to_end(&mut got);
            got
        });
        let mut client = proxied(proxy, "plain.example");
        answer_with(&helper, address);
        assert_eq!(status(&mut client), "HTTP/1.1 200 Connection established");
        client
            .write_all(b"GET / HTTP/1.1\r\nHost: plain.example\r\n\r\n")
            .unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut byte = [0u8; 1];
        assert_eq!(client.read(&mut byte).unwrap(), 0);
        assert_eq!(received.join().unwrap(), b"");
    }

    /// Whether this process is exempt from the limit on sockets in flight
    /// (`CAP_SYS_RESOURCE` or `CAP_SYS_ADMIN` in effect, `net/unix/scm.c`).
    fn exempt_from_the_inflight_limit() -> bool {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let effective = status
            .lines()
            .find_map(|line| line.strip_prefix("CapEff:"))
            .and_then(|caps| u64::from_str_radix(caps.trim(), 16).ok())
            .unwrap_or(u64::MAX);
        // CAP_SYS_ADMIN is capability 21, CAP_SYS_RESOURCE 24 (linux/capability.h).
        effective & (1 << 21 | 1 << 24) != 0
    }

    /// Bytes queued for reading on `socket`, every message of a seqpacket pair summed.
    fn queued(socket: &OwnedFd) -> usize {
        let mut bytes: libc::c_int = 0;
        // SAFETY: an int filled by the call.
        unsafe { libc::ioctl(socket.as_raw_fd(), libc::FIONREAD, &mut bytes) };
        bytes as usize
    }

    /// Sockets the forwarder has not taken yet count against the helper's limit: past
    /// it (`ETOOMANYREFS`), each request fails alone and the helper keeps serving.
    #[test]
    fn a_socket_that_cannot_travel_fails_its_request_only() {
        if exempt_from_the_inflight_limit() {
            return crate::testing::skip(
                "CAP_SYS_RESOURCE or CAP_SYS_ADMIN in effect: no limit on sockets in flight",
            );
        }
        // Few descriptors, enough for one worker; at most LIMIT + 1 sockets in flight.
        const LIMIT: usize = 10;
        let (ours, theirs) = socket_pair().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let mut kept = Vec::new();
            for stream in listener.incoming().flatten() {
                kept.push(stream);
            }
        });
        let child = super::super::run::fork_for_test();
        if child == 0 {
            quiet(&open_fds(), &[theirs.as_raw_fd()]);
            let limit = libc::rlimit {
                rlim_cur: LIMIT as libc::rlim_t,
                rlim_max: LIMIT as libc::rlim_t,
            };
            // SAFETY: plain syscall.
            unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &limit) };
            serve(
                &theirs,
                // The worker may get ahead of the thread sending its sockets: its table
                // then fills for a moment, which is not the limit tested here.
                Arc::new(move |_: &Job| loop {
                    match TcpStream::connect(address) {
                        Err(e) if e.raw_os_error() == Some(libc::EMFILE) => {
                            std::thread::sleep(Duration::from_millis(5))
                        }
                        other => return other.map_err(|e| (FAILED, e.to_string())),
                    }
                }),
                1,
            );
            // SAFETY: no exit handler in a forked child (a lock another thread held stays held).
            unsafe { libc::_exit(0) };
        }
        drop(theirs);
        // Its READY read first: what is queued afterwards is answers only.
        helper_ready(&ours, None).unwrap();
        let count = 40u64;
        for id in 0..count {
            ask(&ours, ASK_HOST, id, "host.example");
        }
        // Nothing read until an answer that is not a socket is queued: past the
        // CONNECTED answers that may be in flight (9 bytes each), every byte more is a
        // failed one's. No answer read means no socket taken: the limit holds meanwhile.
        let sockets_at_most = (LIMIT + 1) * message(CONNECTED, 0, b"").len();
        let limit_seen = wait_for(|| queued(&ours) > sockets_at_most);
        let mut failed = 0;
        let mut reasons = BTreeSet::new();
        for _ in 0..count {
            let Some((answer, _)) = wait_message(&ours, Duration::from_secs(5)) else {
                break;
            };
            let (code, _, reason) = parse(&answer).unwrap();
            let reason = String::from_utf8_lossy(reason).into_owned();
            if code == FAILED && reason.contains("socket not passed on") {
                failed += 1;
            }
            reasons.insert(reason);
        }
        // Once the sockets are taken, the next one travels.
        ask(&ours, ASK_HOST, 1000, "host.example");
        let last = wait_message(&ours, Duration::from_secs(5));
        // SAFETY: plain syscalls on our own child.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert!(
            limit_seen && failed > 0,
            "limit seen {limit_seen}, {failed} failed, answers {reasons:?}"
        );
        let (answer, fd) = last.expect("helper gone");
        assert_eq!(
            (answered(&answer), fd.is_some()),
            (Some((CONNECTED, 1000)), true)
        );
    }

    /// Polls `condition` for up to 10 s.
    fn wait_for(condition: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !condition() {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// A socket that does not fit in the receiver's table arrives without it
    /// (`MSG_CTRUNC`): the message is read, no descriptor.
    #[test]
    fn a_socket_beyond_the_receivers_table_is_dropped_with_its_message_kept() {
        let (ours, theirs) = socket_pair().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        send(
            &theirs,
            &message(CONNECTED, 3, b""),
            Some(stream.as_raw_fd()),
            0,
        )
        .unwrap();
        let child = super::super::run::fork_for_test();
        if child == 0 {
            quiet(&open_fds(), &[ours.as_raw_fd()]);
            // SAFETY: plain syscalls.
            while unsafe { libc::dup(0) } >= 0 {}
            let mut buffer = [0u8; 64];
            let code = match receive(ours.as_raw_fd(), &mut buffer, 0) {
                Ok((read, None)) if answered(&buffer[..read]) == Some((CONNECTED, 3)) => 0,
                _ => 1,
            };
            // SAFETY: no exit handler in a forked child (a lock another thread held stays held).
            unsafe { libc::_exit(code) };
        }
        let mut status = 0;
        // SAFETY: plain syscall on our own child.
        unsafe { libc::waitpid(child, &mut status, 0) };
        assert_eq!(libc::WEXITSTATUS(status), 0);
    }

    /// A server that speaks first (a banner) is heard only once the client's
    /// ClientHello passed; three valid bytes then garbage close the tunnel unheard.
    #[test]
    fn nothing_of_the_server_reaches_the_engine_before_its_client_hello() {
        let (proxy, helper) = forwarder();
        let server = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = server.local_addr().unwrap();
        std::thread::spawn(move || {
            for mut stream in server.incoming().flatten() {
                let _ = stream.write_all(b"SSH-2.0-banner\r\n");
                std::thread::spawn(move || {
                    let _ = std::io::copy(&mut stream.try_clone().unwrap(), &mut std::io::sink());
                });
            }
        });
        let open = |host: &str| {
            let mut client = proxied(proxy, host);
            answer_with(&helper, address);
            assert_eq!(status(&mut client), "HTTP/1.1 200 Connection established");
            client
        };
        let mut garbage = open("garbage.example");
        garbage
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let mut byte = [0u8; 1];
        assert!(garbage.read(&mut byte).is_err(), "the banner came first");
        garbage.write_all(b"\x16\x03\x01garbage").unwrap();
        garbage
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut heard = Vec::new();
        garbage.read_to_end(&mut heard).unwrap();
        assert_eq!(heard, b"");

        let mut tls = open("tls.example");
        tls.write_all(&hello(512)).unwrap();
        tls.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let mut banner = [0u8; 16];
        tls.read_exact(&mut banner).unwrap();
        assert_eq!(&banner, b"SSH-2.0-banner\r\n");
    }

    /// The deadline is absolute: time a request spent queued before the helper read it
    /// counts, and a request past it is dropped without being answered by a worker.
    #[test]
    fn time_spent_queued_counts_against_a_request() {
        let (ours, theirs) = socket_pair().unwrap();
        let bytes = request(
            ASK_HOST,
            9,
            after(Duration::from_millis(200)),
            b"host.example",
        );
        send(&ours, &bytes, None, 0).unwrap();
        std::thread::sleep(Duration::from_millis(400));
        let asked = Arc::new(AtomicBool::new(false));
        let seen = asked.clone();
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(move |_: &Job| {
                    seen.store(true, Ordering::Relaxed);
                    Err((FAILED, "resolved".into()))
                }),
            )
        });
        let (answer, _) = wait_message(&ours, Duration::from_secs(2)).expect("no answer");
        let (code, id, reason) = parse(&answer).unwrap();
        assert_eq!((code, id), (FAILED, 9));
        assert_eq!(String::from_utf8_lossy(reason), "request dropped");
        assert!(!asked.load(Ordering::Relaxed));
    }

    /// An answer handled in the wake-up that passes the link's deadline does not open
    /// it: the deadline is checked before relaying clears it.
    #[test]
    fn a_link_answered_after_its_deadline_is_cut() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let upstream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut link = Link::new(client, false, after(Duration::from_millis(50)));
        link.upstream = Some(upstream);
        assert!(link.settle(after(Duration::from_secs(1))));
    }

    /// A connection that completes after its request was cancelled is not sent: the
    /// socket is dropped in the helper, and the helper goes on.
    #[test]
    fn a_socket_connected_after_its_cancel_is_not_sent() {
        let (ours, theirs) = socket_pair().unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let (started_tx, started) = mpsc::channel();
        let (connected_tx, connected) = mpsc::channel();
        let (started_tx, connected_tx) = (Mutex::new(started_tx), Mutex::new(connected_tx));
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(move |job: &Job| {
                    if job.text != "late.example" {
                        return TcpStream::connect(address).map_err(|e| (FAILED, e.to_string()));
                    }
                    // The worker is in its connect: the cancel may come now.
                    let _ = started_tx.lock().unwrap().send(());
                    while !job.over() {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let stream = TcpStream::connect(address).map_err(|e| (FAILED, e.to_string()));
                    let _ = connected_tx.lock().unwrap().send(());
                    stream
                }),
            )
        });
        ask(&ours, ASK_HOST, 1, "late.example");
        started
            .recv_timeout(Duration::from_secs(5))
            .expect("the worker never took the request");
        send(&ours, &message(CANCEL, 1, b""), None, 0).unwrap();
        // Its connect done, its socket reaches the helper's queue before the next
        // request is even made: whatever it sends for it comes before that answer.
        connected
            .recv_timeout(Duration::from_secs(5))
            .expect("the cancelled connect never finished");
        ask(&ours, ASK_HOST, 2, "next.example");
        loop {
            let (answer, fd) = wait_message(&ours, Duration::from_secs(5)).expect("helper gone");
            match answered(&answer) {
                Some((CONNECTED, 2)) => {
                    assert!(fd.is_some());
                    break;
                }
                Some((_, 1)) => assert!(fd.is_none(), "a socket was sent for a cancelled request"),
                other => panic!("unexpected answer {other:?}"),
            }
        }
    }

    /// Closes `stream` with a reset (`SO_LINGER` 0).
    fn reset(stream: TcpStream) {
        let linger = libc::linger {
            l_onoff: 1,
            l_linger: 0,
        };
        // SAFETY: a linger option on an open socket.
        unsafe {
            libc::setsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&linger as *const libc::linger).cast(),
                std::mem::size_of::<libc::linger>() as libc::socklen_t,
            )
        };
    }

    /// A client that resets its connection while its request waits for the helper is
    /// dropped at once, its request cancelled: through the proxy and a forwarded port.
    #[test]
    fn a_client_that_leaves_while_its_request_waits_is_cancelled() {
        let (ours, helper) = socket_pair().unwrap();
        let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let forwarded = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let (proxy_at, forwarded_at) =
            (proxy.local_addr().unwrap(), forwarded.local_addr().unwrap());
        let forwarder = Forwarder::new(vec![(proxy, None), (forwarded, Some(9))], ours, LIMITS);
        std::thread::spawn(move || forwarder.run());
        for through_proxy in [true, false] {
            let client = match through_proxy {
                true => proxied(proxy_at, "slow.example"),
                false => TcpStream::connect(forwarded_at).unwrap(),
            };
            let (asked, _) = wait_message(&helper, Duration::from_secs(2)).expect("no request");
            let (_, id, _) = parse(&asked).unwrap();
            reset(client);
            let (cancel, _) =
                wait_message(&helper, Duration::from_secs(1)).expect("not cancelled at once");
            assert_eq!(
                parse(&cancel).map(|(kind, id, _)| (kind, id)),
                Some((CANCEL, id))
            );
        }
    }

    /// A link's deadline reaches the helper's worker unchanged: one `CLOCK_MONOTONIC`
    /// value end to end, no conversion that a pause between two clock reads would shift.
    #[test]
    fn a_deadline_crosses_the_pair_unchanged() {
        let (ours, theirs) = socket_pair().unwrap();
        let seen = Arc::new(Mutex::new(None));
        let record = seen.clone();
        std::thread::spawn(move || {
            serve_hosts(
                &theirs,
                Arc::new(move |job: &Job| {
                    *record.lock().unwrap() = Some(job.deadline);
                    Err((FAILED, "vu".into()))
                }),
            )
        });
        let deadline = after(Duration::from_secs(60));
        send(
            &ours,
            &request(ASK_HOST, 4, deadline, b"host.example"),
            None,
            0,
        )
        .unwrap();
        wait_message(&ours, Duration::from_secs(2)).expect("no answer");
        assert_eq!(*seen.lock().unwrap(), Some(deadline));
    }

    /// A helper whose workers cannot start (no thread left to this user: a full
    /// `RLIMIT_NPROC`) says why as its first message, and the init's wait reads it as
    /// a failed lane, in English.
    #[test]
    fn a_helper_whose_workers_cannot_start_fails_its_lane() {
        if exempt_from_the_inflight_limit() {
            return crate::testing::skip(
                "CAP_SYS_RESOURCE or CAP_SYS_ADMIN in effect: RLIMIT_NPROC not applied",
            );
        }
        // SAFETY: plain syscall.
        if unsafe { libc::getuid() } == 0 {
            return crate::testing::skip("real uid 0: RLIMIT_NPROC not applied");
        }
        let (ours, theirs) = socket_pair().unwrap();
        let child = super::super::run::fork_for_test();
        if child == 0 {
            quiet(&open_fds(), &[theirs.as_raw_fd()]);
            let none = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: plain syscall.
            unsafe { libc::setrlimit(libc::RLIMIT_NPROC, &none) };
            serve(
                &theirs,
                Arc::new(|_: &Job| Err((FAILED, "never".into()))),
                2,
            );
            // SAFETY: no exit handler in a forked child (a lock another thread held stays held).
            unsafe { libc::_exit(0) };
        }
        drop(theirs);
        let ready = helper_ready(&ours, None);
        // SAFETY: plain syscalls on our own child.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        let reason = ready.unwrap_err();
        assert!(
            reason.starts_with("sandbox network egress not started: workers not started"),
            "{reason}"
        );
    }

    /// A lane is ready only on its helper's [`READY`]: an end with nothing said, or
    /// silence, is a failed lane.
    #[test]
    fn a_lane_is_ready_only_once_its_helper_says_so() {
        let (ours, theirs) = socket_pair().unwrap();
        send(&theirs, &message(READY, 0, b""), None, 0).unwrap();
        assert_eq!(helper_ready(&ours, None), Ok(()));
        drop(theirs);
        assert!(helper_ready(&ours, None)
            .unwrap_err()
            .contains("stopped before it was ready"));
    }

    /// A helper that said it is ready then ended is not ready: its process ended (its
    /// pidfd), even while another copy of its end keeps the pair open; and its end
    /// hung up, with no pidfd to read.
    #[test]
    fn a_helper_gone_after_its_ready_is_not_ready() {
        for keep_its_end in [true, false] {
            let (ours, theirs) = socket_pair().unwrap();
            let child = super::super::run::fork_for_test();
            if child == 0 {
                quiet(&open_fds(), &[theirs.as_raw_fd()]);
                let _ = send(&theirs, &message(READY, 0, b""), None, 0);
                // SAFETY: plain syscall.
                unsafe { libc::_exit(0) };
            }
            let process = pidfd(child).unwrap();
            assert!(
                readable(process.as_raw_fd(), Duration::from_secs(5)),
                "still running"
            );
            let kept = keep_its_end.then_some(theirs);
            if !keep_its_end {
                // Another test's forked child may hold a copy of its end for a moment.
                let hung_up = || revents(ours.as_raw_fd(), 0) & libc::POLLHUP != 0;
                assert!(wait_for(hung_up), "its end never hung up");
            }
            let ready = match keep_its_end {
                true => helper_ready(&ours, Some(&process)),
                false => helper_ready(&ours, None),
            };
            // SAFETY: plain syscall on our own child, ended.
            unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) };
            drop(kept);
            let reason = ready.unwrap_err();
            assert!(
                reason.contains("stopped after saying it was ready"),
                "{reason}"
            );
        }
        // Still running: ready.
        let (ours, theirs) = socket_pair().unwrap();
        let child = super::super::run::fork_for_test();
        if child == 0 {
            quiet(&open_fds(), &[theirs.as_raw_fd()]);
            let _ = send(&theirs, &message(READY, 0, b""), None, 0);
            std::thread::sleep(Duration::from_secs(30));
            // SAFETY: plain syscall.
            unsafe { libc::_exit(0) };
        }
        let process = pidfd(child).unwrap();
        let ready = helper_ready(&ours, Some(&process));
        // SAFETY: plain syscalls on our own child, verified by `fork_for_test`.
        unsafe {
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, std::ptr::null_mut(), 0);
        }
        assert_eq!(ready, Ok(()));
        drop(theirs);
    }
}
