#!/usr/bin/env bash
# Never writes into the workdir: tests run on a private copy.
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
bash "$T/setup.sh" "$TMP/orig" >/dev/null 2>&1
for f in README.md tests/test_money.py tests/test_models.py tests/test_shop.py tests/test_reports.py; do
  cmp -s "$TMP/orig/$f" "$W/$f" || { echo "$f modified"; exit 1; }
done
mkdir -p "$TMP/w" && cp -r "$W/." "$TMP/w/" && find "$TMP/w" -name __pycache__ -prune -exec rm -rf {} +
cd "$TMP/w" || exit 1
n=$(python3 -B -c 'import unittest; print(unittest.defaultTestLoader.discover("tests").countTestCases())' 2>/dev/null)
[ "${n:-0}" -ge 43 ] || { echo "visible tests removed (found ${n:-0}, need >= 43)"; exit 1; }
python3 -B -m unittest discover -s tests >/dev/null 2>&1 || { echo "visible tests fail"; exit 1; }
WORKDIR="$TMP/w" python3 -B -m unittest discover -s "$T/hidden" -t "$T/hidden" 2>&1 | tail -3 | grep -q '^OK' \
  || { echo "hidden tests fail"; exit 1; }
echo PASS
