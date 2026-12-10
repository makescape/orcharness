#!/usr/bin/env bash
set -eu
T="$(cd "$(dirname "$0")" && pwd)"
mkdir -p "$1"
python3 -B - "$T/../../../tc/code-mode" "$1" <<'PY'
import sys
from pathlib import Path
sys.path.insert(0, sys.argv[1])
import workload
workload.fixture(Path(sys.argv[2]))
PY
