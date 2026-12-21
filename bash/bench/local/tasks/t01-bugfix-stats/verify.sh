#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; bash "$T/setup.sh" "$TMP/orig"
diff -r -x __pycache__ "$TMP/orig/tests" "$W/tests" >/dev/null || { echo "tests/ modified"; exit 1; }
cd "$W" && python3 -m unittest discover -s tests >/dev/null 2>&1 || { echo "visible tests fail"; exit 1; }
WORKDIR="$W" python3 -m unittest discover -s "$T" -p hidden_test.py 2>&1 | tail -3 | grep -q '^OK' || { echo "hidden tests fail"; exit 1; }
echo PASS
