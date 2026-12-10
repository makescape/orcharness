#!/usr/bin/env bash
cd "$1" && python3 - <<'PY'
import json, math, collections
rows = []
for l in open("access.log"):
    f = l.split()
    if len(f) != 6: continue
    try: st = int(f[4]); lat = float(f[5])
    except ValueError: continue
    rows.append((f[0], f[1].strip("[]"), st, lat))
n = len(rows)
cnt = collections.Counter(r[0] for r in rows)
lats = sorted(r[3] for r in rows)
mins = collections.Counter(r[1][:16] for r in rows)
json.dump({"total": n, "errors_5xx": sum(1 for r in rows if 500 <= r[2] <= 599),
 "top_ips": [{"ip": a, "count": b} for a, b in sorted(cnt.items(), key=lambda kv: (-kv[1], kv[0]))[:3]],
 "p95_latency_ms": round(lats[math.ceil(0.95 * n) - 1] * 1000),
 "busiest_minute": sorted(mins.items(), key=lambda kv: (-kv[1], kv[0]))[0][0]}, open("report.json", "w"))
PY
