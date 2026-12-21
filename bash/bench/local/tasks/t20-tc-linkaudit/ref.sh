#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
python3 -B - "$T/../../../tc/code-mode" "$1" > "$LH_FINAL_TEXT" <<'PY'
import json, sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import workload
print("RESULT " + json.dumps(workload.expected(Path(sys.argv[2]))))
PY
