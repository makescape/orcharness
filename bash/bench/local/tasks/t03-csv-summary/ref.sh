#!/usr/bin/env bash
cd "$1" && python3 - <<'PY'
import csv, collections
agg = {}; sk = 0
for row in csv.DictReader(open("employees.csv", newline="")):
    s = row["salary"].strip()
    if not s.isdigit(): sk += 1; continue
    a = agg.setdefault(row["department"], [0, 0]); a[0] += 1; a[1] += int(s)
rows = sorted(((d, c, t) for d, (c, t) in agg.items()), key=lambda x: (-x[2], x[0]))
with open("summary.csv", "w", newline="") as f:
    w = csv.writer(f); w.writerow(["department", "headcount", "total_salary", "avg_salary"])
    for d, c, t in rows: w.writerow([d, c, t, "%.2f" % (t / c)])
open("skipped.txt", "w").write(str(sk))
PY
