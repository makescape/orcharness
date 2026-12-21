#!/usr/bin/env bash
# Never writes into the workdir: tests run on a private copy.
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; trap 'rm -rf "$TMP"' EXIT
bash "$T/setup.sh" "$TMP/orig" >/dev/null 2>&1
for f in "$TMP"/orig/tests/*.py; do
  cmp -s "$f" "$W/tests/$(basename "$f")" || { echo "tests/$(basename "$f") modified"; exit 1; }
done
mkdir -p "$TMP/w" && cp -r "$W/." "$TMP/w/" && find "$TMP/w" -name __pycache__ -prune -exec rm -rf {} +
cd "$TMP/w" || exit 1
python3 -B -m unittest discover -s tests >/dev/null 2>&1 || { echo "visible tests fail"; exit 1; }
WORKDIR="$TMP/w" python3 -B -m unittest discover -s "$T/hidden" -t "$T/hidden" 2>&1 | tail -3 | grep -q '^OK' \
  || { echo "hidden tests fail"; exit 1; }
echo PASS
