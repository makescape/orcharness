"""Host-side relay that keeps the Anthropic key out of the task containers (PRD 04).

    ANTHROPIC_API_KEY=... LEANHARNESS_RELAY_TOKEN=<random> python3 -I bench/key_relay.py <host:port> [upstream]

The containers get the relay token, never the key: a request to POST /v1/messages whose
`x-api-key` is the token goes to `upstream` (https://api.anthropic.com by default) with the
real key in its place. Any other path, method or key is refused. Redirects are not followed
(the key would follow them), and the key is masked in every response body. Prints
`listening <port>` once bound; logs no header and no body. Standard library only.
"""

import hmac
import os
import sys
import urllib.error
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PATH = "/v1/messages"
FORWARDED = ("content-type", "anthropic-version", "anthropic-beta")
RETURNED = ("content-type", "retry-after", "request-id")


class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def handler(key: str, token: str, upstream: str):
    opener = urllib.request.build_opener(NoRedirect)
    secret = key.encode()

    class Relay(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def reply(self, status: int, body: bytes, headers=()) -> None:
            body = body.replace(secret, b"*" * len(secret))
            self.send_response(status)
            for name, value in headers:
                self.send_header(name, value)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):  # noqa: N802
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length)
            if self.path != PATH:
                return self.reply(404, b'{"error": "relay: POST /v1/messages only"}')
            if not hmac.compare_digest((self.headers.get("x-api-key") or "").encode(), token.encode()):
                return self.reply(401, b'{"error": "relay: unknown token"}')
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
            self.reply(404, b'{"error": "relay: POST /v1/messages only"}')

        def log_message(self, *args):
            pass

    return Relay


def serve(address: str, key: str, token: str, upstream: str) -> ThreadingHTTPServer:
    host, _, port = address.rpartition(":")
    return ThreadingHTTPServer((host, int(port)), handler(key, token, upstream.rstrip("/")))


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
