#!/usr/bin/env bash
set -u
W="$1"
python3 -I -B - "$W/toolbar.json" <<'PY' || exit 1
import json, sys
try:
    doc = json.load(open(sys.argv[1]))
except Exception as e:
    print("toolbar.json unreadable:", e); sys.exit(1)
palette = {"red": "#D32F2F", "green": "#388E3C", "blue": "#1976D2", "orange": "#F57C00", "gray": "#616161"}
buttons = [dict(id="save", label="SAVE", color="green"), dict(id="open", label="OPEN", color="blue"),
           dict(id="print", label="PRINT", color="blue"), dict(id="send", label="SEND", color="orange"),
           dict(id="close", label="CLOSE", color="red")]
expected = {"title": "Invoice editor", "palette": palette, "buttons": buttons, "height": 46}
if doc != expected:
    for k in expected:
        if doc.get(k) != expected[k]:
            print("mismatch", k, json.dumps(doc.get(k))[:300])
    if set(doc) != set(expected):
        print("keys", sorted(doc))
    sys.exit(1)
print("PASS")
PY
