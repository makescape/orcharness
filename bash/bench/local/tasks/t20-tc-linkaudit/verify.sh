#!/usr/bin/env bash
set -u
T="$(cd "$(dirname "$0")" && pwd)"
[ -n "${LH_FINAL_TEXT:-}" ] && [ -s "$LH_FINAL_TEXT" ] || { echo "no final answer"; exit 1; }
python3 -B - "$T/../../../tc/code-mode" "$1" "$LH_FINAL_TEXT" <<'PY' || exit 1
import sys, tempfile
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import workload
root = Path(sys.argv[2])
ref = Path(tempfile.mkdtemp()); workload.fixture(ref)
if workload.snapshot(root) != workload.snapshot(ref):
    print("fixture modified"); sys.exit(1)
try:
    workload.check(open(sys.argv[3]).read(), workload.expected(root))
except ValueError as e:
    print("answer rejected: %s" % str(e)[:300]); sys.exit(1)
PY
echo PASS
