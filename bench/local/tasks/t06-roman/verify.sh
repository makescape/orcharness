#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
[ -f "$W/roman.py" ] || { echo "roman.py missing"; exit 1; }
WORKDIR="$W" python3 -m unittest discover -s "$T" -p hidden_test.py 2>&1 | tail -3 | grep -q '^OK' || { echo "hidden tests fail"; exit 1; }
echo PASS
