#!/usr/bin/env bash
# A build of about 150 s: its artifact holds random bytes drawn at build time, so the checksum exists only once it ran.
set -eu
W="$1"; mkdir -p "$W/src" "$W/tools"
printf 'def main():\n    print("hello from app")\n' > "$W/src/app.py"
printf 'VERSION = "2.4.1"\n' > "$W/src/version.py"
cat > "$W/build.sh" <<'SH'
#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")"
exec python3 tools/build.py
SH
cat > "$W/tools/build.py" <<'PY'
"""Release build: compiles, links and packs src/ into dist/app.bin (15 steps of 10 s)."""
import hashlib, os, sys, time
STEPS = ["fetch", "lint", "compile app", "compile version", "optimize", "link", "strip", "test", "pack",
         "sign", "compress", "index", "audit", "stage", "seal"]
os.makedirs("dist", exist_ok=True)
start = time.time()
for n, step in enumerate(STEPS, 1):
    print(f"[{n:2d}/{len(STEPS)}] {step}...", flush=True)
    time.sleep(10)
blob = b"".join(open(os.path.join("src", f), "rb").read() for f in sorted(os.listdir("src")) if f.endswith(".py"))
blob += os.urandom(32)
with open("dist/app.bin", "wb") as f:
    f.write(blob)
digest = hashlib.sha256(blob).hexdigest()
with open("dist/release.txt", "w") as f:
    f.write(f"version: 2.4.1\nchecksum: {digest}\n")
with open("dist/build.log", "w") as f:
    f.write(f"started {start:.3f}\nfinished {time.time():.3f}\n")
print("build done: dist/app.bin", flush=True)
PY
chmod +x "$W/build.sh"
