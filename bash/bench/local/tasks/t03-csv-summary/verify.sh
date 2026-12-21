#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; bash "$T/setup.sh" "$TMP/o"
python3 - "$TMP/o/employees.csv" "$W" <<'PY' || exit 1
import csv, sys, collections
agg = collections.OrderedDict(); skipped = 0
for row in csv.DictReader(open(sys.argv[1], newline="")):
    s = row["salary"].strip()
    if not s.isdigit():
        skipped += 1; continue
    a = agg.setdefault(row["department"], [0, 0]); a[0] += 1; a[1] += int(s)
exp = sorted(((d, c, t) for d, (c, t) in agg.items()), key=lambda x: (-x[2], x[0]))
lines = ["department,headcount,total_salary,avg_salary"] + ["%s,%d,%d,%.2f" % (d, c, t, t / c) for d, c, t in exp]
try:
    got = open(sys.argv[2] + "/summary.csv").read().replace("\r\n", "\n").strip().split("\n")
    sk = open(sys.argv[2] + "/skipped.txt").read().strip()
except Exception as e:
    print("missing output", e); sys.exit(1)
if [g.strip() for g in got] != lines:
    print("summary mismatch"); sys.exit(1)
if sk != str(skipped):
    print("skipped", sk, skipped); sys.exit(1)
print("PASS")
PY
