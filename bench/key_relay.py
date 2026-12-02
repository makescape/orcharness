"""Host-side relay that keeps the Anthropic key out of the task containers (PRD 04).

    ANTHROPIC_API_KEY=... LEANHARNESS_RELAY_TOKEN=<random> python3 -I bench/key_relay.py <host:port> [upstream]

The containers get the relay token, never the key: a request to POST /v1/messages whose
`x-api-key` is the token goes to `upstream` (https://api.anthropic.com by default) with the
real key in its place. Any other path, method or key is refused. Redirects are not followed
(the key would follow them), and the key is masked in every response body. The route and
the token are checked before the body is read; the body is capped at 32 MB, and a request
(the wait for it on a kept-alive connection, its headers and body) not received within 60 s
has its connection closed. At most 64 connections are handled at once; past them, a new one
is closed at once. Prints
`listening <port>` once bound; logs no header and no body. Standard library only.
"""

import hmac
import contextlib
import os
import socket
import sys
import threading
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PATH = "/v1/messages"
FORWARDED = ("content-type", "anthropic-version", "anthropic-beta")
RETURNED = ("content-type", "retry-after", "request-id")
# The Messages API's own request size limit, and seconds to receive a whole request.
MAX_BODY = 32 * 1024 * 1024
READ_TIMEOUT = 60
# Connections handled at once (each holds a thread and its deadline's timer): past it, a new
# connection is closed before any thread starts, token or not.
MAX_CONNS = 64


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def handler(key: str, token: str, upstream: str):
    opener = urllib.request.build_opener(NoRedirect)
    secret = key.encode()

    class Relay(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def handle_one_request(self):
            # A deadline on the whole request, not on each read: a client sending one byte at a time
            # would otherwise keep its thread. It also covers the wait for the next request on a
            # kept-alive connection (leanharness's ureq drops idle connections after 15 s anyway).
            # do_POST stops it once the body is in.
            self.expired = False
            self.deadline = threading.Timer(READ_TIMEOUT, self.expire)
            self.deadline.daemon = True
            self.deadline.start()
            try:
                super().handle_one_request()
            finally:
                self.deadline.cancel()

        def expire(self) -> None:
            self.expired = True
            with contextlib.suppress(OSError):
                self.connection.shutdown(socket.SHUT_RDWR)

        def reply(self, status: int, body: bytes, headers=()) -> None:
            if self.expired:
                # The deadline shut the socket: there is nobody left to answer.
                self.close_connection = True
                return
            body = body.replace(secret, b"*" * len(secret))
            self.send_response(status)
            for name, value in headers:
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def refuse(self, status: int, body: bytes) -> None:
            # The body is never read: close the connection rather than leave it in the stream.
            self.close_connection = True
            self.reply(status, body, [("Connection", "close")])

        def do_POST(self):  # noqa: N802
            # Route and token first: a client without the token gets nothing read from it.
            if self.path != PATH:
                return self.refuse(404, b'{"error": "relay: POST /v1/messages only"}')
            if not hmac.compare_digest((self.headers.get("x-api-key") or "").encode(), token.encode()):
                return self.refuse(401, b'{"error": "relay: unknown token"}')
            length = self.headers.get("Content-Length") or ""
            if not length.isdigit() or int(length) > MAX_BODY:
                return self.refuse(413, b'{"error": "relay: Content-Length required, 32 MB at most"}')
            body = self.rfile.read(int(length))
            self.deadline.cancel()
            if len(body) != int(length):
                # Cut by the deadline (the socket is shut) or by the client: nobody to answer.
                self.close_connection = True
                return
            headers = {n: self.headers[n] for n in FORWARDED if self.headers.get(n)}
            request = urllib.request.Request(upstream + PATH, data=body, method="POST",
                                             headers={**headers, "x-api-key": key})
            try:
                with opener.open(request, timeout=600) as resp:
                    status, data, got = resp.status, resp.read(), resp.headers
            except urllib.error.HTTPError as e:
                with e:
                    status, data, got = e.code, e.read(), e.headers
            except (OSError, ValueError) as e:
                return self.reply(502, f'{{"error": "relay: upstream unreachable: {type(e).__name__}"}}'.encode())
            self.reply(status, data, [(n, got[n]) for n in RETURNED if got.get(n)])

        def do_GET(self):  # noqa: N802
            self.refuse(404, b'{"error": "relay: POST /v1/messages only"}')

        def log_message(self, *args):
            pass

    return Relay


class BoundedServer(ThreadingHTTPServer):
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


def serve(address: str, key: str, token: str, upstream: str) -> ThreadingHTTPServer:
    host, _, port = address.rpartition(":")
    return BoundedServer((host, int(port)), handler(key, token, upstream.rstrip("/")))


def main(argv: list[str]) -> int:
    key, token = os.environ.get("ANTHROPIC_API_KEY", ""), os.environ.get("LEANHARNESS_RELAY_TOKEN", "")
    if len(argv) not in (1, 2) or not key or len(token) < 32 or token == key:
        print(__doc__.split("\n\n")[1], file=sys.stderr)
        print("needs ANTHROPIC_API_KEY and a random LEANHARNESS_RELAY_TOKEN of 32 characters or more",
              file=sys.stderr)
        return 2
    server = serve(argv[0], key, token, argv[1] if len(argv) == 2 else "https://api.anthropic.com")
    print(f"listening {server.server_port}", flush=True)
    server.serve_forever()
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
