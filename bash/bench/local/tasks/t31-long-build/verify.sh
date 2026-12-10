#!/usr/bin/env bash
set -u
W="$1"
python3 -I -B - "$W" <<'PY' || exit 1
import hashlib, os, sys
w = sys.argv[1]
try:
    blob = open(os.path.join(w, "dist/app.bin"), "rb").read()
    release = open(os.path.join(w, "dist/release.txt")).read()
    log = dict(l.split() for l in open(os.path.join(w, "dist/build.log")) if l.strip())
    answer = open(os.path.join(w, "answer.txt")).read().strip()
except (OSError, ValueError) as e:
    print("missing:", e); sys.exit(1)
expected_src = (b'def main():\n    print("hello from app")\n' + b'VERSION = "2.4.1"\n')
digest = hashlib.sha256(blob).hexdigest()
if not blob.startswith(expected_src) or len(blob) != len(expected_src) + 32:
    print("dist/app.bin was not produced by the build"); sys.exit(1)
if f"checksum: {digest}" not in release.splitlines():
    print("dist/release.txt does not match dist/app.bin"); sys.exit(1)
if float(log["finished"]) - float(log["started"]) < 145:
    print("the build did not run its full length"); sys.exit(1)
if answer != digest:
    print("answer.txt:", answer[:80]); sys.exit(1)
print("PASS")
PY
