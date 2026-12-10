#!/usr/bin/env bash
cd "$1" && python3 -I -B - <<'PY'
import json
doc = json.load(open("toolbar.json"))
doc["buttons"][2]["color"] = "blue"
doc["buttons"][3]["label"] = "SEND"
open("toolbar.json", "w").write(json.dumps(doc, indent=2) + "\n")
PY
