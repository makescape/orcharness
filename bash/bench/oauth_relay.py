"""Host-side OAuth relay for the orcharness-kernel arm (PRD 05): the real token stays on the host.

    CLAUDE_CODE_OAUTH_TOKEN=<real> ORCHARNESS_BASH_FAKE_TOKEN=sk-ant-oat01-<random> \\
    ORCHARNESS_BASH_PROXY_AUTH=<user>:<password> [ORCHARNESS_BASH_CERT_DAYS=<n>] \\
    python3 -I bench/oauth_relay.py <host:port> <ca dir> [upstream]

The task container runs Claude Code with the fake token, `HTTPS_PROXY` pointing here (with
the proxy credential) and `NODE_EXTRA_CA_CERTS` naming this session's CA. At start, a CA and a
certificate for api.anthropic.com are made with `openssl` in a private directory, removed at
exit, valid ORCHARNESS_BASH_CERT_DAYS days (2 by default; compare.sh sizes it to the whole arm); only the CA certificate (public) is written to `<ca dir>/ca.pem`. A `CONNECT` to
api.anthropic.com:443 is answered here: TLS ends here, each request must be one of ROUTES (the
inference calls; any other method or path is refused) and carry
`Authorization: Bearer <fake token>`, which becomes the real token, and goes to `upstream`
(https://api.anthropic.com by default) without following redirects, asking for an uncompressed
body (a compressed one is refused); the real token is masked in every response. A `CONNECT` to
any other host is tunnelled unread, to a public address only: its name is resolved here and a
loopback, private, link-local or reserved address is refused, so the relay never opens the
host's local or private services to the container. Plain HTTP requests are refused. Without the proxy credential, nothing is relayed. A request (head and body) must
arrive within 60 s, the TLS handshake end within 30 s, its body is capped at 32 MB, at most 64
connections at once. Prints
`listening <port>` once ready, then `relayed <method> <path> <status>` per relayed request; logs
no query, no header and no body. Standard library and openssl only.
"""

import base64
import contextlib
import hmac
import http.client
import ipaddress
import os
import select
import shutil
import signal
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import urllib.parse
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

API_HOST = "api.anthropic.com"
TOKEN_ENV = "CLAUDE_CODE_OAUTH_TOKEN"
FAKE_ENV = "ORCHARNESS_BASH_FAKE_TOKEN"
AUTH_ENV = "ORCHARNESS_BASH_PROXY_AUTH"
DAYS_ENV = "ORCHARNESS_BASH_CERT_DAYS"
FAKE_PREFIX = "sk-ant-oat01-"
MAX_BODY = 32 * 1024 * 1024
READ_TIMEOUT = 60
HANDSHAKE_TIMEOUT = 30
MAX_CONNS = 64
# The only (method, path) the real token is presented to: Claude Code's inference calls. Any other
# route of api.anthropic.com is refused before the substitution.
ROUTES = {("POST", "/v1/messages"), ("POST", "/v1/messages/count_tokens")}
# Not forwarded either way: they describe one hop, not the request.
HOP = {"connection", "keep-alive", "proxy-authorization", "proxy-connection", "te", "trailer",
       "transfer-encoding", "upgrade", "host", "content-length"}


def make_certs(directory: Path, days: int = 2) -> None:
    """ca.pem / ca.key, then leaf.pem / leaf.key for api.anthropic.com, valid `days` days: past
    them, every new TLS connection of the containers fails."""
    ec = ["-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes"]
    run = lambda *args: subprocess.run(["openssl", *args], cwd=directory, check=True,  # noqa: E731
                                       stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
    run("req", "-x509", *ec, "-keyout", "ca.key", "-out", "ca.pem", "-days", str(days),
        "-subj", "/CN=orcharness-bash bench session CA",
        "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign,cRLSign")
    run("req", *ec, "-keyout", "leaf.key", "-out", "leaf.csr", "-subj", f"/CN={API_HOST}")
    (directory / "leaf.ext").write_text(
        f"subjectAltName=DNS:{API_HOST}\nbasicConstraints=critical,CA:FALSE\n"
        "keyUsage=critical,digitalSignature\nextendedKeyUsage=serverAuth\n"
        "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid\n")
    run("x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial",
        "-days", str(days), "-out", "leaf.pem", "-extfile", "leaf.ext")


class Masker:
    """Replaces `secret` in a stream of chunks, even across two chunks."""

    def __init__(self, secret: bytes):
        self.secret, self.carry = secret, b""

    def feed(self, data: bytes, last: bool = False) -> bytes:
        data = (self.carry + data).replace(self.secret, b"*" * len(self.secret))
        # Kept back: the last len(secret) - 1 bytes, all of a shorter chunk.
        cut = len(data) if last else max(0, len(data) - (len(self.secret) - 1))
        self.carry = data[cut:]
        return data[:cut]


def public_address(host: str, port: int):
    """The first address `host` resolves to when it is a public one, else None."""
    try:
        infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError:
        return None
    for family, _, _, _, sockaddr in infos:
        if ipaddress.ip_address(sockaddr[0].split("%")[0]).is_global:
            return family, sockaddr
    return None


def tunnel(a: socket.socket, b: socket.socket) -> None:
    while True:
        ready, _, _ = select.select([a, b], [], [], 600)
        if not ready:
            return
        for sock in ready:
            data = sock.recv(65536)
            if not data:
                return
            (b if sock is a else a).sendall(data)


def handler(real: str, fake: str, proxy_auth: str, context: ssl.SSLContext, upstream: str):
    target = urllib.parse.urlsplit(upstream)
    expected_proxy = "Basic " + base64.b64encode(proxy_auth.encode()).decode()

    class Timed(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def handle_one_request(self):
            # A deadline on the whole request head and body, as in the PRD 04 relay.
            self.deadline = threading.Timer(READ_TIMEOUT, self.expire)
            self.deadline.daemon = True
            self.deadline.start()
            try:
                super().handle_one_request()
            finally:
                self.deadline.cancel()

        def expire(self) -> None:
            with contextlib.suppress(OSError):
                self.connection.shutdown(socket.SHUT_RDWR)

        def refuse(self, status: int, text: str, headers=()) -> None:
            self.close_connection = True
            body = text.encode()
            self.send_response(status)
            for name, value in headers:
                self.send_header(name, value)
            self.send_header("Connection", "close")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    class Api(Timed):
        """Requests inside the TLS session for api.anthropic.com."""

        def forward(self):
            route = urllib.parse.urlsplit(self.path).path
            if not self.path.startswith("/") or (self.command, route) not in ROUTES:
                return self.refuse(403, '{"error": "relay: route not relayed"}')
            given = (self.headers.get("Authorization") or "").encode()
            if not hmac.compare_digest(given, f"Bearer {fake}".encode()):
                return self.refuse(401, '{"error": "relay: unknown token"}')
            length = self.headers.get("Content-Length") or "0"
            if not length.isdigit() or int(length) > MAX_BODY or self.headers.get("Transfer-Encoding"):
                return self.refuse(413, '{"error": "relay: a Content-Length of 32 MB at most"}')
            body = self.rfile.read(int(length))
            self.deadline.cancel()
            if len(body) != int(length):
                self.close_connection = True
                return
            # Every case of the names replaced here goes: the upstream gets one of each.
            headers = {k: v for k, v in self.headers.items()
                       if k.lower() not in HOP | {"authorization", "accept-encoding"}}
            headers["Authorization"] = f"Bearer {real}"
            # The mask reads the bytes as sent: a compressed body would hide the token.
            headers["Accept-Encoding"] = "identity"
            kind = http.client.HTTPSConnection if target.scheme == "https" else http.client.HTTPConnection
            conn = kind(target.hostname, target.port, timeout=600)
            try:
                conn.request(self.command, self.path, body=body if body or self.command != "GET" else None,
                             headers=headers)
                resp = conn.getresponse()
            except (OSError, http.client.HTTPException) as e:
                return self.refuse(502, f'{{"error": "relay: upstream unreachable: {type(e).__name__}"}}')
            # compare.sh's probe reads it: the pinned client got through the proxy, CA and fake token.
            print(f"relayed {self.command} {route} {resp.status}", flush=True)
            if (resp.getheader("Content-Encoding") or "identity").lower() != "identity":
                conn.close()
                return self.refuse(502, '{"error": "relay: compressed upstream body refused"}')
            # The body is streamed (server-sent events), its end marked by closing the connection.
            self.close_connection = True
            self.send_response(resp.status, resp.reason)
            for name, value in resp.getheaders():
                if name.lower() not in HOP:
                    self.send_header(name, value.replace(real, "*" * len(real)))
            self.send_header("Connection", "close")
            self.end_headers()
            masker = Masker(real.encode())
            while chunk := resp.read1(65536):
                self.wfile.write(masker.feed(chunk))
                self.wfile.flush()
            self.wfile.write(masker.feed(b"", last=True))
            conn.close()

        do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_HEAD = forward  # noqa: N815

    class Proxy(Timed):
        def do_CONNECT(self):  # noqa: N802
            given = (self.headers.get("Proxy-Authorization") or "").encode()
            if not hmac.compare_digest(given, expected_proxy.encode()):
                return self.refuse(407, "relay: proxy credential required",
                                   [("Proxy-Authenticate", 'Basic realm="orcharness-bash"')])
            host, _, port = self.path.rpartition(":")
            if not host or not port.isdigit():
                return self.refuse(400, "relay: CONNECT host:port")
            self.deadline.cancel()
            self.close_connection = True
            if host.lower() == API_HOST and port == "443":
                self.send_response(200, "Connection Established")
                self.end_headers()
                with contextlib.suppress(OSError, ssl.SSLError):
                    # A client silent during the handshake frees its slot; then each request
                    # has its own deadline (Timed) and the response stream none.
                    self.connection.settimeout(HANDSHAKE_TIMEOUT)
                    tls = context.wrap_socket(self.connection, server_side=True)
                    tls.settimeout(None)
                    Api(tls, self.client_address, self.server)
                    tls.close()
                return
            # The address checked is the one connected to: no second resolution.
            target_address = public_address(host, int(port))
            if target_address is None:
                return self.refuse(403, "relay: a public destination only")
            family, sockaddr = target_address
            remote = socket.socket(family, socket.SOCK_STREAM)
            remote.settimeout(30)
            try:
                remote.connect(sockaddr)
            except OSError:
                remote.close()
                return self.refuse(502, "relay: host unreachable")
            remote.settimeout(None)
            self.send_response(200, "Connection Established")
            self.end_headers()
            with remote, contextlib.suppress(OSError):
                tunnel(self.connection, remote)

        def do_GET(self):  # noqa: N802
            self.refuse(405, "relay: CONNECT only")

        do_POST = do_PUT = do_HEAD = do_GET  # noqa: N815

    return Proxy


class BoundedServer(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.slots = threading.BoundedSemaphore(MAX_CONNS)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            return self.shutdown_request(request)
        super().process_request(request, client_address)

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()


def serve(address: str, real: str, fake: str, proxy_auth: str, certs: Path,
          upstream: str = f"https://{API_HOST}") -> ThreadingHTTPServer:
    """`certs` holds leaf.pem and leaf.key (make_certs)."""
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(certs / "leaf.pem", certs / "leaf.key")
    host, _, port = address.rpartition(":")
    return BoundedServer((host, int(port)), handler(real, fake, proxy_auth, context, upstream))


def main(argv: list[str]) -> int:
    real, fake, auth = (os.environ.get(n, "") for n in (TOKEN_ENV, FAKE_ENV, AUTH_ENV))
    days = os.environ.get(DAYS_ENV, "2")
    if (len(argv) not in (2, 3) or not real or not fake.startswith(FAKE_PREFIX) or len(fake) < 40
            or fake == real or ":" not in auth or len(auth) < 32 or not days.isdigit() or int(days) < 1):
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        print(f"needs {TOKEN_ENV}, a random {FAKE_ENV} ({FAKE_PREFIX}..., 40 characters or more) and a "
              f"random {AUTH_ENV} (user:password, 32 characters or more); {DAYS_ENV}: a number of days",
              file=sys.stderr)
        return 2
    # `kill` (compare.sh's EXIT trap) goes through `finally`: the private keys are removed.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))
    private = Path(tempfile.mkdtemp(prefix="oauth-relay-"))
    try:
        make_certs(private, int(days))
        out = Path(argv[1])
        out.mkdir(parents=True, exist_ok=True)
        shutil.copy(private / "ca.pem", out / "ca.pem")
        server = serve(argv[0], real, fake, auth, private, *argv[2:])
        print(f"listening {server.server_port}", flush=True)
        server.serve_forever()
    finally:
        shutil.rmtree(private, ignore_errors=True)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
