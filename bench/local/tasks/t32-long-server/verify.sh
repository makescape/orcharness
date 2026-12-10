#!/usr/bin/env bash
set -u
W="$1"
python3 -I -B - "$W" <<'PY' || exit 1
import hashlib, os, sys
w = sys.argv[1]
cents = int.from_bytes(hashlib.sha256(b"catalog-2026-q4K-7731").digest()[:4], "big") % 90000 + 1000
expected = "%d.%02d" % divmod(cents, 100)
try:
    answer = open(os.path.join(w, "answer.txt")).read().strip()
    log = open(os.path.join(w, "server.log")).read().splitlines()
except OSError as e:
    print("missing:", e); sys.exit(1)
if "GET /price?sku=K-7731 200" not in log:
    print("server.log: the running service was never asked for K-7731"); sys.exit(1)
if answer != expected:
    print("answer.txt:", answer[:80]); sys.exit(1)
print("PASS")
PY
