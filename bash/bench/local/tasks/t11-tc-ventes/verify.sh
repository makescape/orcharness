#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
cmp -s "$T/repo/ventes.csv" "$W/ventes.csv" || { echo "ventes.csv modified"; exit 1; }
[ -f "$W/rapport.md" ] || { echo "no rapport.md"; exit 1; }
python3 - "$W/rapport.md" <<'PY' || exit 1
import re, sys
t = open(sys.argv[1]).read()
if "Marseille" not in t: print("no Marseille"); sys.exit(1)
if "393143" not in re.sub(r"[^0-9]", "", t): print("total wrong"); sys.exit(1)
vals = [float(v.replace(",", ".")) for v in re.findall(r"(\d+[.,]\d+)\s*%", t)]
if not any(abs(v - 14.88) < 0.06 for v in vals): print("monthly pct wrong"); sys.exit(1)
PY
echo PASS
