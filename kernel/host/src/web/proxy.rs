//! The HTTPS proxy of a task's kernel: `CONNECT host:443` on a port of 127.0.0.1, and
//! nothing else. It resolves and connects itself, to public addresses only, checked as
//! `orcharness.fetch` checks them ([`Resolver`]); the harness decides on each host and
//! journals it ([`ProxyGate`]). What the tunnel carries is encrypted, and not looked at.
//!
//! Every answer is short and at once: a refusal, a name that does not resolve and a host
//! that does not answer each have a status and a reason, so that a package manager fails
//! instead of waiting. The credential of a kernel that ended opens nothing, and its
//! tunnels are cut; so is a tunnel whose answer ended ([`Lease`]: its cell, its turn, or a
//! secret the task met since).
use super::Resolver;
use base64::Engine as _;
use orcharness_kernel_core::harness::{Lease, ProxyGate, RunningProxy};
use std::io;
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Notify};

const MAX_HEAD: usize = 16 * 1024;
/// For a client to send its request, and for each address to answer.
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
/// Package managers open tens of connections at once, never hundreds.
const MAX_CONNECTIONS: usize = 512;
/// How often a tunnel checks that its kernel still runs and its answer holds, when nothing
/// woke it before ([`RunningProxy::revoke`]).
const TUNNEL_CHECK: Duration = Duration::from_millis(500);
/// Why a connection allowed is not carried: what allowed it no longer holds.
const ENDED: &str = "the answer that allowed it ended";

struct HttpsProxy {
    port: u16,
    thread: std::thread::JoinHandle<()>,
    /// Wakes every tunnel to ask whether it still holds.
    revoked: Arc<Notify>,
    /// Dropped, it ends the thread, which is never joined: the last holder of a proxy may
    /// be one of its own connections.
    _stop: oneshot::Sender<()>,
}

impl RunningProxy for HttpsProxy {
    fn port(&self) -> u16 {
        self.port
    }

    fn alive(&self) -> bool {
        !self.thread.is_finished()
    }

    fn revoke(&self) {
        self.revoked.notify_waiters();
    }
}

/// Starts a proxy on 127.0.0.1, on `port` unless it is 0.
pub fn start(gate: Arc<dyn ProxyGate>, port: u16) -> io::Result<Box<dyn RunningProxy>> {
    start_with(gate, port, Resolver::default())
}

fn start_with(
    gate: Arc<dyn ProxyGate>,
    port: u16,
    resolver: Resolver,
) -> io::Result<Box<dyn RunningProxy>> {
    let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (stop, stopped) = oneshot::channel();
    let revoked = Arc::new(Notify::new());
    let woken = Arc::clone(&revoked);
    let thread = std::thread::Builder::new()
        .name("orcharness-kernel-proxy".into())
        .spawn(move || {
            runtime.block_on(async {
                tokio::select! {
                    () = serve(listener, gate, resolver, woken) => {}
                    _ = stopped => {}
                }
            });
            // A person may still have a card open for one of its connections.
            runtime.shutdown_background();
        })?;
    Ok(Box::new(HttpsProxy {
        port,
        thread,
        revoked,
        _stop: stop,
    }))
}

async fn serve(
    listener: std::net::TcpListener,
    gate: Arc<dyn ProxyGate>,
    resolver: Resolver,
    revoked: Arc<Notify>,
) {
    let Ok(listener) = TcpListener::from_std(listener) else {
        return;
    };
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let Ok((client, _)) = listener.accept().await else {
            // Out of descriptors, for a moment: the ones in use come back.
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let connection = Connection {
            gate: Arc::clone(&gate),
            resolver: resolver.clone(),
            open: Arc::clone(&open),
            revoked: Arc::clone(&revoked),
        };
        let crowded = open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS;
        tokio::spawn(async move { connection.run(client, crowded).await });
    }
}

struct Connection {
    gate: Arc<dyn ProxyGate>,
    resolver: Resolver,
    open: Arc<AtomicUsize>,
    revoked: Arc<Notify>,
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

/// What the client is answered instead of a tunnel: a status, and why.
struct Refusal(&'static str, String);

impl Connection {
    async fn run(&self, mut client: TcpStream, crowded: bool) {
        let _ = client.set_nodelay(true);
        let opened = match crowded {
            true => Err(Refusal(
                "503 Service Unavailable",
                "too many connections at once".into(),
            )),
            false => self.open(&mut client).await,
        };
        match opened {
            Ok((mut host, credential, lease)) => {
                if client.write_all(b"HTTP/1.1 200 OK\r\n\r\n").await.is_err() {
                    return;
                }
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut client, &mut host) => {}
                    () = self.ended(&credential, lease) => {}
                }
            }
            Err(Refusal(status, reason)) => {
                let body = format!("orcharness: {reason}\n");
                let challenge = match status.starts_with("407") {
                    true => "Proxy-Authenticate: Basic realm=\"orcharness\"\r\n",
                    false => "",
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\n{challenge}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = client.write_all(answer.as_bytes()).await;
                let _ = client.shutdown().await;
            }
        }
    }

    /// Returns once the kernel that opened the tunnel is gone, or the answer that let it
    /// open no longer holds: asked again when the harness says one may have ended, and
    /// every [`TUNNEL_CHECK`] whatever it says.
    async fn ended(&self, credential: &str, lease: Lease) {
        loop {
            // Listening before looking: a revocation between the two is not missed.
            let woken = self.revoked.notified();
            tokio::pin!(woken);
            woken.as_mut().enable();
            if !self.holds(credential, lease).await {
                return;
            }
            tokio::select! {
                () = woken => {}
                () = tokio::time::sleep(TUNNEL_CHECK) => {}
            }
        }
    }

    /// Whether the answer `lease` stands for still lets `credential`'s tunnel open.
    async fn holds(&self, credential: &str, lease: Lease) -> bool {
        let gate = Arc::clone(&self.gate);
        let holder = credential.to_owned();
        tokio::task::spawn_blocking(move || gate.holds(&holder, &lease))
            .await
            .unwrap_or(false)
    }

    async fn open(&self, client: &mut TcpStream) -> Result<(TcpStream, String, Lease), Refusal> {
        let head = tokio::time::timeout(HEAD_TIMEOUT, read_head(client))
            .await
            .ok()
            .flatten()
            .ok_or_else(|| Refusal("400 Bad Request", "malformed proxy request".into()))?;
        let credential = head
            .credential
            .filter(|credential| self.gate.knows(credential))
            .ok_or_else(|| {
                Refusal(
                    "407 Proxy Authentication Required",
                    "this proxy serves the kernel of one session: keep the proxy variables as given".into(),
                )
            })?;
        let Some((host, port)) = head.tunnel else {
            return Err(Refusal(
                "403 Forbidden",
                "only HTTPS leaves the sandbox: use https:// instead of http://".into(),
            ));
        };
        let gate = Arc::clone(&self.gate);
        let (asked, holder) = (host.clone(), credential.clone());
        // It journals, and may wait for a person.
        let allowed = tokio::task::spawn_blocking(move || gate.allow(&holder, &asked, port))
            .await
            .unwrap_or_else(|_| Err("the harness failed on it".into()))
            .map_err(|reason| {
                Refusal(
                    "403 Forbidden",
                    format!("connection to {host}:{port} refused: {reason}"),
                )
            })?;
        // The answer may end before the host is reached, or while it is (its cell, its turn,
        // a secret met): the host is not reached for it, nor a tunnel opened that would close
        // at once. The command that asked is told, as of any connection that failed.
        let lease = allowed.lease;
        let reached = match self.holds(&credential, lease).await {
            false => Err(None),
            true => match tokio::time::timeout(CONNECT_TIMEOUT, self.connect(&host, port))
                .await
                .unwrap_or_else(|_| Err("it did not answer in time".into()))
            {
                Ok(stream) if self.holds(&credential, lease).await => Ok(stream),
                Ok(_) => Err(None),
                Err(reason) => Err(Some(reason)),
            },
        };
        let (reason, refusal) = match reached {
            Ok(stream) => return Ok((stream, credential, lease)),
            Err(None) => (
                ENDED.to_owned(),
                Refusal(
                    "403 Forbidden",
                    format!("connection to {host}:{port} refused: {ENDED}"),
                ),
            ),
            Err(Some(reason)) => (
                reason.clone(),
                Refusal(
                    "502 Bad Gateway",
                    format!("connection to {host}:{port} failed: {reason}"),
                ),
            ),
        };
        let gate = Arc::clone(&self.gate);
        let _ =
            tokio::task::spawn_blocking(move || gate.failed(&credential, &allowed, &host, &reason))
                .await;
        Err(refusal)
    }

    async fn connect(&self, host: &str, port: u16) -> Result<TcpStream, String> {
        let mut last = "it has no address".to_owned();
        for address in self.resolver.public_addresses(host, port).await? {
            match tokio::time::timeout(ADDRESS_TIMEOUT, TcpStream::connect(address)).await {
                Ok(Ok(stream)) => {
                    let _ = stream.set_nodelay(true);
                    return Ok(stream);
                }
                Ok(Err(error)) => last = error.to_string(),
                Err(_) => last = "it did not answer in time".into(),
            }
        }
        Err(last)
    }
}

struct Head {
    /// `None` for anything but a CONNECT to a host and a port.
    tunnel: Option<(String, u16)>,
    /// The user name of the Basic credential.
    credential: Option<String>,
}

async fn read_head(client: &mut TcpStream) -> Option<Head> {
    let mut bytes = Vec::new();
    // Byte by byte past the first read would cost a call each: a client sends its head
    // whole and waits for the answer, so nothing of a tunnel comes with it. A plain HTTP
    // request may send its body with its head: the head ends at the first blank line.
    let end = loop {
        let mut chunk = [0u8; 2048];
        let read = client.read(&mut chunk).await.ok().filter(|n| *n > 0)?;
        let from = bytes.len().saturating_sub(3);
        bytes.extend_from_slice(&chunk[..read]);
        if let Some(at) = bytes[from..].windows(4).position(|w| w == b"\r\n\r\n") {
            let end = from + at + 4;
            if end > MAX_HEAD {
                return None;
            }
            break end;
        }
        if bytes.len() > MAX_HEAD {
            return None;
        }
    };
    parse_head(std::str::from_utf8(&bytes[..end]).ok()?)
}

fn parse_head(text: &str) -> Option<Head> {
    let mut lines = text.split("\r\n");
    let mut request = lines.next()?.split(' ');
    let (method, target) = (request.next()?, request.next()?);
    if !request.next()?.starts_with("HTTP/1.") {
        return None;
    }
    let tunnel = match method.eq_ignore_ascii_case("CONNECT") {
        true => {
            let (host, port) = target.rsplit_once(':')?;
            let host = host.trim_matches(['[', ']']);
            Some((host.to_owned(), port.parse().ok()?))
        }
        false => None,
    };
    let credential = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
        .and_then(|(_, value)| {
            let (scheme, encoded) = value.trim().split_once(' ')?;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(encoded.trim())
                .ok()
                .filter(|_| scheme.eq_ignore_ascii_case("basic"))?;
            let (user, _) = std::str::from_utf8(&decoded).ok()?.split_once(':')?;
            Some(user.to_owned())
        });
    Some(Head { tunnel, credential })
}

#[cfg(test)]
mod tests {
    use super::*;
    use orcharness_kernel_core::harness::Allowed;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpStream as Client};
    use std::sync::Mutex;

    /// Knows `good` until it is told the kernel ended, allows what `hosts` names.
    struct Rules {
        known: Mutex<bool>,
        /// The answers given still hold.
        held: Mutex<bool>,
        hosts: Vec<&'static str>,
        seen: Mutex<Vec<String>>,
    }

    impl ProxyGate for Rules {
        fn knows(&self, credential: &str) -> bool {
            credential == "good" && *self.known.lock().unwrap()
        }
        fn allow(&self, _: &str, host: &str, port: u16) -> Result<Allowed, String> {
            self.seen.lock().unwrap().push(format!("{host}:{port}"));
            match self.hosts.contains(&host) && port == 443 {
                true => Ok(Allowed {
                    lease: Lease::Cell {
                        generation: 1,
                        epoch: 0,
                    },
                    kernel: "main".into(),
                    generation: 1,
                    turn: 1,
                }),
                false => Err("refused by the user".into()),
            }
        }
        fn holds(&self, credential: &str, _: &Lease) -> bool {
            self.knows(credential) && *self.held.lock().unwrap()
        }
        fn failed(&self, _: &str, _: &Allowed, host: &str, reason: &str) {
            self.seen
                .lock()
                .unwrap()
                .push(format!("{host} failed: {reason}"));
        }
    }

    fn rules(hosts: &[&'static str]) -> Arc<Rules> {
        Arc::new(Rules {
            known: Mutex::new(true),
            held: Mutex::new(true),
            hosts: hosts.to_vec(),
            seen: Mutex::default(),
        })
    }

    /// An upstream that answers what it was sent, upper case.
    fn upstream() -> SocketAddr {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for client in listener.incoming().flatten() {
                std::thread::spawn(move || {
                    let mut client = client;
                    let mut buffer = [0u8; 64];
                    while let Ok(n @ 1..) = client.read(&mut buffer) {
                        let _ = client.write_all(&buffer[..n].to_ascii_uppercase());
                    }
                });
            }
        });
        address
    }

    fn ask(port: u16, request: &str, credential: Option<&str>) -> (Client, String) {
        let mut client = Client::connect(("127.0.0.1", port)).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let credential = credential.map_or(String::new(), |credential| {
            let encoded = base64::engine::general_purpose::STANDARD.encode(credential);
            format!("Proxy-Authorization: Basic {encoded}\r\n")
        });
        write!(client, "{request} HTTP/1.1\r\n{credential}\r\n").unwrap();
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") && client.read(&mut byte).unwrap() == 1 {
            head.push(byte[0]);
        }
        (client, String::from_utf8(head).unwrap())
    }

    #[test]
    fn a_tunnel_opens_for_a_known_kernel_and_an_allowed_host_only() {
        let gate = rules(&["registry.example", "inside.example", "gone.invalid"]);
        let resolver = Resolver::with_hosts([
            ("registry.example", upstream(), true),
            // A public name that leads into the machine, as after a rebinding.
            ("inside.example", upstream(), false),
        ]);
        let proxy = start_with(Arc::clone(&gate) as _, 0, resolver).unwrap();
        let port = proxy.port();
        let good = Some("good:orcharness");

        let (mut tunnel, head) = ask(port, "CONNECT registry.example:443", good);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        tunnel.write_all(b"hello").unwrap();
        let mut answer = [0u8; 5];
        tunnel.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HELLO");

        // No credential, or another task's: nothing is even asked of the harness.
        for credential in [None, Some("other:orcharness"), Some("")] {
            let (_, head) = ask(port, "CONNECT registry.example:443", credential);
            assert!(head.starts_with("HTTP/1.1 407"), "{head}");
            assert!(head.contains("Proxy-Authenticate: Basic"), "{head}");
        }
        assert_eq!(*gate.seen.lock().unwrap(), ["registry.example:443"]);

        for (request, status) in [
            ("CONNECT elsewhere.example:443", "403"),
            ("CONNECT registry.example:22", "403"),
            ("GET http://registry.example/", "403"),
            ("CONNECT registry.example", "400"),
        ] {
            let (mut client, head) = ask(port, request, good);
            assert!(
                head.starts_with(&format!("HTTP/1.1 {status}")),
                "{request}: {head}"
            );
            let mut body = String::new();
            let _ = client.read_to_string(&mut body);
            assert!(body.starts_with("orcharness: "), "{request}: {body}");
        }
        // Allowed by the harness, refused by its address, or without one.
        for (host, reason) in [
            ("inside.example", "refused address"),
            ("gone.invalid", "could not be resolved"),
        ] {
            let (_, head) = ask(port, &format!("CONNECT {host}:443"), good);
            assert!(head.starts_with("HTTP/1.1 502"), "{host}: {head}");
            let seen = gate.seen.lock().unwrap().last().cloned().unwrap();
            assert!(
                seen.contains(host) && seen.contains(reason),
                "{host}: {seen}"
            );
        }

        // The kernel ended: its tunnel is cut and its credential opens nothing.
        *gate.known.lock().unwrap() = false;
        // Closed: an end of stream or a reset, never a read that only timed out.
        tunnel
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let closed = loop {
            match tunnel.read(&mut answer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                other => break other,
            }
        };
        match closed {
            Ok(read) => assert_eq!(read, 0, "the tunnel still carries data"),
            Err(error) => assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::NotConnected
                ),
                "the tunnel is not closed: {error}"
            ),
        }
        let (_, head) = ask(port, "CONNECT registry.example:443", good);
        assert!(head.starts_with("HTTP/1.1 407"), "{head}");
    }

    /// Ninth review: a tunnel lasts as long as the answer that opened it. When the harness
    /// says one may have ended, it asks at once and closes, without waiting for its look.
    #[test]
    fn a_tunnel_closes_once_its_answer_no_longer_holds() {
        let gate = rules(&["registry.example"]);
        let resolver = Resolver::with_hosts([("registry.example", upstream(), true)]);
        let proxy = start_with(Arc::clone(&gate) as _, 0, resolver).unwrap();
        let (mut tunnel, head) = ask(
            proxy.port(),
            "CONNECT registry.example:443",
            Some("good:orcharness"),
        );
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        tunnel.write_all(b"hello").unwrap();
        let mut answer = [0u8; 5];
        tunnel.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"HELLO");
        // Still held: woken, it stays open.
        proxy.revoke();
        tunnel.write_all(b"again").unwrap();
        tunnel.read_exact(&mut answer).unwrap();
        assert_eq!(&answer, b"AGAIN");
        // Its cell ended: closed well before the next look.
        *gate.held.lock().unwrap() = false;
        let revoked = std::time::Instant::now();
        proxy.revoke();
        tunnel
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let closed = loop {
            match tunnel.read(&mut answer) {
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                other => break other,
            }
        };
        assert!(
            matches!(closed, Ok(0)) || closed.is_err(),
            "the tunnel still carries data: {closed:?}"
        );
        assert!(revoked.elapsed() < TUNNEL_CHECK, "{:?}", revoked.elapsed());
    }

    /// Eleventh review: an answer that ended before the host is reached never reaches it,
    /// and fails as a connection that could not be made: journaled, told to who asked.
    #[test]
    fn an_answer_that_ended_first_reaches_no_host_and_says_why() {
        let gate = rules(&["registry.example"]);
        *gate.held.lock().unwrap() = false;
        let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let resolver =
            Resolver::with_hosts([("registry.example", host.local_addr().unwrap(), true)]);
        let proxy = start_with(Arc::clone(&gate) as _, 0, resolver).unwrap();
        let (mut client, head) = ask(
            proxy.port(),
            "CONNECT registry.example:443",
            Some("good:orcharness"),
        );
        assert!(head.starts_with("HTTP/1.1 403"), "{head}");
        let mut body = String::new();
        let _ = client.read_to_string(&mut body);
        assert!(body.contains(ENDED), "{body}");
        host.set_nonblocking(true).unwrap();
        let reached = host.accept();
        assert!(
            reached
                .as_ref()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::WouldBlock),
            "the host was reached: {reached:?}"
        );
        assert_eq!(
            *gate.seen.lock().unwrap(),
            [
                "registry.example:443".to_owned(),
                format!("registry.example failed: {ENDED}")
            ]
        );
    }

    /// A3 (fifth review): a plain HTTP request whose body comes with its head is refused
    /// at once, never after the client gave up waiting.
    #[test]
    fn a_request_sent_with_its_body_is_answered_at_once() {
        let proxy = start(rules(&["registry.example"]) as _, 0).unwrap();
        let mut client = Client::connect(("127.0.0.1", proxy.port())).unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let credential = base64::engine::general_purpose::STANDARD.encode("good:orcharness");
        write!(
            client,
            "POST http://registry.example/ HTTP/1.1\r\nProxy-Authorization: Basic {credential}\r\n\
             Content-Length: 5\r\n\r\nhello"
        )
        .unwrap();
        let started = std::time::Instant::now();
        let mut answer = String::new();
        let _ = client.read_to_string(&mut answer);
        assert!(answer.starts_with("HTTP/1.1 403"), "{answer}");
        assert!(started.elapsed() < Duration::from_secs(4));
    }

    /// A6 (sixth review): a head of `MAX_HEAD` bytes is read, one byte more is refused,
    /// wherever the read that crosses the limit ends.
    #[test]
    fn a_request_head_is_bounded_to_the_byte() {
        let proxy = start(rules(&["registry.example"]) as _, 0).unwrap();
        let credential = base64::engine::general_purpose::STANDARD.encode("good:orcharness");
        for (extra, status) in [(0, "HTTP/1.1 403"), (1, "HTTP/1.1 400")] {
            let start = format!(
                "CONNECT elsewhere.example:443 HTTP/1.1\r\nProxy-Authorization: Basic {credential}\r\nX-Pad: "
            );
            let pad = MAX_HEAD + extra - start.len() - "\r\n\r\n".len();
            let head = format!("{start}{}\r\n\r\n", "a".repeat(pad));
            assert_eq!(head.len(), MAX_HEAD + extra);
            let mut client = Client::connect(("127.0.0.1", proxy.port())).unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            client.write_all(head.as_bytes()).unwrap();
            let mut answer = String::new();
            let _ = client.read_to_string(&mut answer);
            assert!(answer.starts_with(status), "{extra}: {answer}");
        }
    }

    #[test]
    fn a_dropped_proxy_leaves_its_port_which_another_takes() {
        let proxy = start(rules(&[]) as _, 0).unwrap();
        let port = proxy.port();
        assert!(proxy.alive());
        drop(proxy);
        let refused = (0..100).any(|_| {
            std::thread::sleep(Duration::from_millis(20));
            Client::connect(("127.0.0.1", port)).is_err()
        });
        assert!(refused, "a client of a stopped proxy learns it at once");
        let again = start(rules(&[]) as _, port).unwrap();
        assert_eq!(again.port(), port);
    }

    #[test]
    fn a_request_head_is_read_strictly() {
        let head = parse_head(
            "CONNECT [2606:4700::1111]:443 HTTP/1.1\r\nproxy-authorization: basic Z29vZDpv\r\n\r\n",
        )
        .unwrap();
        assert_eq!(head.tunnel, Some(("2606:4700::1111".into(), 443)));
        assert_eq!(head.credential.as_deref(), Some("good"));
        for bad in [
            "",
            "CONNECT\r\n\r\n",
            "CONNECT a:443\r\n\r\n",
            "CONNECT a:x HTTP/1.1\r\n\r\n",
        ] {
            assert!(parse_head(bad).is_none(), "{bad:?}");
        }
        let bearer = "CONNECT a:443 HTTP/1.1\r\nProxy-Authorization: Bearer Z29vZDpv\r\n\r\n";
        assert!(parse_head(bearer).unwrap().credential.is_none());
    }
}
