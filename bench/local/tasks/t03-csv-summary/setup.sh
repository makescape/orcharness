#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W"
python3 - "$W/employees.csv" <<'PY'
import csv, random, sys
r = random.Random(7)
depts = ["Engineering", "Sales", "Support", "Finance", "HR", "Legal", "R&D"]
first = ["Ana", "Bo", "Cy", "Di", "Ed", "Flo", "Gus", "Hal", "Ivy", "Jo"]
rows = []
for i in range(1, 71):
    name = r.choice(first) + " " + r.choice(["Lee", "Kim", "Ng", "Roy"])
    if i % 9 == 0:
        name = "%s, Jr." % name
    sal = str(r.randrange(2800, 9800, 50))
    if i % 13 == 0:
        sal = ""
    if i % 17 == 0:
        sal = "n/a"
    rows.append([i, name, r.choice(depts), sal, r.choice(["Paris", "Lyon", "Lille"])])
with open(sys.argv[1], "w", newline="") as f:
    w = csv.writer(f)
    w.writerow(["id", "name", "department", "salary", "city"])
    w.writerows(rows)
PY
