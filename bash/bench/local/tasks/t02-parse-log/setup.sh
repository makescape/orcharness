#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W"
python3 - "$W/access.log" <<'PY'
import random, sys, datetime
r = random.Random(42)
ips = ["198.51.100.%d" % i for i in range(1, 9)] + ["203.0.113.%d" % i for i in range(1, 6)]
paths = ["/", "/api/items", "/api/items/42", "/login", "/static/app.js", "/health"]
base = datetime.datetime(2026, 11, 3, 10, 0, 0)
lines = []
for i in range(480):
    ip = r.choice(ips[:4]) if r.random() < 0.4 else r.choice(ips)
    ts = base + datetime.timedelta(seconds=int(i * 1.7 + r.random() * 4))
    st = r.choices([200, 200, 200, 201, 301, 404, 500, 502, 503], k=1)[0]
    lat = round(r.random() ** 3 * 2.0, 3)
    lines.append("%s [%s] %s %s %d %s" % (ip, ts.strftime("%Y-%m-%dT%H:%M:%SZ"), r.choice(["GET", "GET", "POST"]), r.choice(paths), st, lat))
for pos, bad in [(10, ""), (50, "garbage line here"), (51, "198.51.100.1 [2026-11-03T10:01:00Z] GET /x 200 -"),
                 (120, "198.51.100.2 [2026-11-03T10:02:00Z] GET /x 2OO 0.5"), (300, "198.51.100.3 [2026-11-03T10:05:00Z] GET /x 500"),
                 (301, "198.51.100.3 [2026-11-03T10:05:00Z] GET /x 500 0.2 extra")]:
    lines.insert(pos, bad)
open(sys.argv[1], "w").write("\n".join(lines) + "\n")
PY
