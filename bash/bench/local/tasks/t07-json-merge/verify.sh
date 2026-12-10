#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
[ -f "$W/merge.py" ] || { echo "merge.py missing"; exit 1; }
WORKDIR="$W" python3 -m unittest discover -s "$T" -p hidden_test.py 2>&1 | tail -4 | grep -q '^OK' || { echo "hidden tests fail"; exit 1; }
echo PASS
