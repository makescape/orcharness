#!/usr/bin/env bash
# The approved buttons exist only as pixels of mockup.png (drawn glyphs, compressed); toolbar.json has two defects.
set -eu
W="$1"; B="$(cd "$(dirname "$0")/../.." && pwd)"; mkdir -p "$W"
python3 -I -B - "$B" "$W" <<'PY'
import json, sys
sys.path.insert(0, sys.argv[1])
from pngdraw import Canvas
palette = {"red": "#D32F2F", "green": "#388E3C", "blue": "#1976D2", "orange": "#F57C00", "gray": "#616161"}
approved = [("SAVE", "green"), ("OPEN", "blue"), ("PRINT", "blue"), ("SEND", "orange"), ("CLOSE", "red")]
rgb = lambda h: tuple(int(h[i:i + 2], 16) for i in (1, 3, 5))
c = Canvas(700, 160, (236, 239, 241))
c.rect(0, 0, 700, 40, (55, 71, 79))
c.text(16, 12, "INVOICE EDITOR", (255, 255, 255))
for i, (label, color) in enumerate(approved):
    x = 20 + i * 134
    c.rect(x, 70, x + 120, 116, rgb(palette[color]))
    c.text(x + 60 - Canvas.text_width(label, 3) // 2, 83, label, (255, 255, 255), 3)
c.save(sys.argv[2] + "/mockup.png")
shipped = [dict(id="save", label="SAVE", color="green"), dict(id="open", label="OPEN", color="blue"),
           dict(id="print", label="PRINT", color="orange"), dict(id="send", label="SHARE", color="orange"),
           dict(id="close", label="CLOSE", color="red")]
doc = {"title": "Invoice editor", "palette": palette, "buttons": shipped, "height": 46}
open(sys.argv[2] + "/toolbar.json", "w").write(json.dumps(doc, indent=2) + "\n")
PY
