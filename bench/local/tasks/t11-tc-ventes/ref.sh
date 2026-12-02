#!/usr/bin/env bash
set -eu
cd "$1"
python3 - <<'PY'
import csv, collections
rows = list(csv.DictReader(open("ventes.csv")))
city = collections.Counter(); month = collections.Counter()
for r in rows:
    v = int(r["quantite"]) * float(r["prix_unitaire"]); city[r["ville"]] += v; month[r["date"][:7]] += v
out = ["# Rapport", "", "Total: %.2f euros" % sum(city.values()), "", "## Villes"]
out += ["- %s: %.2f euros" % kv for kv in city.most_common(3)]
out += ["", "## Monthly evolution"]
prev = None
for m in sorted(month):
    out.append("- %s: %.2f euros%s" % (m, month[m], "" if prev is None else " (%+.2f %%)" % ((month[m] / prev - 1) * 100)))
    prev = month[m]
open("rapport.md", "w").write("\n".join(out) + "\n")
PY
