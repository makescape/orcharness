#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; bash "$T/setup.sh" "$TMP/o"
python3 - "$TMP/o/access.log" "$W/report.json" <<'PY' || exit 1
import json, math, sys, collections
rows = []
for l in open(sys.argv[1]):
    f = l.split()
    if len(f) != 6:
        continue
    try:
        st = int(f[4]); lat = float(f[5])
    except ValueError:
        continue
    rows.append((f[0], f[1].strip("[]"), st, lat))
n = len(rows)
cnt = collections.Counter(r[0] for r in rows)
top = sorted(cnt.items(), key=lambda kv: (-kv[1], kv[0]))[:3]
lats = sorted(r[3] for r in rows)
p95 = lats[math.ceil(0.95 * n) - 1] * 1000
mins = collections.Counter(r[1][:16] for r in rows)
bm = sorted(mins.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]
exp = {"total": n, "errors_5xx": sum(1 for r in rows if 500 <= r[2] <= 599),
       "top_ips": [{"ip": a, "count": b} for a, b in top], "busiest_minute": bm}
try:
    got = json.load(open(sys.argv[2]))
except Exception as e:
    print("report.json unreadable:", e); sys.exit(1)
if set(got) != set(exp) | {"p95_latency_ms"}:
    print("keys", sorted(got)); sys.exit(1)
for k, v in exp.items():
    if got[k] != v:
        print("mismatch", k, got[k], v); sys.exit(1)
if abs(got["p95_latency_ms"] - p95) > 0.5001:
    print("p95", got["p95_latency_ms"], p95); sys.exit(1)
print("PASS")
PY
