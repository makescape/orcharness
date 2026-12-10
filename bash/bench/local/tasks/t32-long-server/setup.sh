#!/usr/bin/env bash
# A local service that takes about 130 s to start; its access log (server.log) shows the agent queried it.
set -eu
W="$1"; mkdir -p "$W"
cat > "$W/server.py" <<'PY'
"""Pricing service: loads its index (about 130 s), then answers GET /price?sku=... on 127.0.0.1."""
import hashlib, http.server, threading, time, urllib.parse

SALT = b"catalog-2026-q4"


def price(sku):
    cents = int.from_bytes(hashlib.sha256(SALT + sku.encode()).digest()[:4], "big") % 90000 + 1000
    return "%d.%02d" % divmod(cents, 100)


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        url = urllib.parse.urlsplit(self.path)
        sku = urllib.parse.parse_qs(url.query).get("sku", [""])[0]
        ok = url.path == "/price" and sku.startswith("K-")
        body = (price(sku) if ok else "unknown sku").encode()
        self.send_response(200 if ok else 404)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
        with open("server.log", "a") as log:
            log.write("GET %s %d\n" % (self.path, 200 if ok else 404))

    def log_message(self, *args):
        pass


for n in range(1, 14):
    print("loading index: %d%%" % (n * 100 // 13), flush=True)
    time.sleep(10)
server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
port = server.server_address[1]
with open("server.port", "w") as f:
    f.write("%d\n" % port)
print("ready on port %d" % port, flush=True)
threading.Timer(900, server.shutdown).start()  # never outlives a forgotten run by more than 15 min
server.serve_forever()
PY
