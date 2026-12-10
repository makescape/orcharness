#!/usr/bin/env bash
# The values exist only as pixels of chart.png (drawn glyphs, compressed): no text file holds them.
set -eu
W="$1"; B="$(cd "$(dirname "$0")/../.." && pwd)"; mkdir -p "$W"
python3 -I -B - "$B" "$W/chart.png" <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
from pngdraw import Canvas
months = ["JAN", "FEB", "MAR", "APR", "MAY", "JUN"]
values = [842, 913, 1067, 1048, 976, 887]
c = Canvas(640, 420)
c.text(170, 20, "MONTHLY SIGNUPS", scale=3)
base, left = 360, 60
c.rect(left, 70, left + 2, base, (90, 90, 90))
c.rect(left, base, 610, base + 2, (90, 90, 90))
for i, (m, v) in enumerate(zip(months, values)):
    x = left + 25 + i * 90
    h = v * 250 // 1100
    c.rect(x, base - h, x + 56, base, (52, 101, 164))
    label = str(v)
    c.text(x + 28 - Canvas.text_width(label) // 2, base - h - 22, label)
    c.text(x + 28 - Canvas.text_width(m) // 2, base + 12, m)
c.save(sys.argv[2])
PY
