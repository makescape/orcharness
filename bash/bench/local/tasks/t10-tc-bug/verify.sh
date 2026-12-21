#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
cmp -s "$T/repo/test_calc.py" "$W/test_calc.py" || { echo "test_calc.py modified"; exit 1; }
cd "$W" && python3 -B -m unittest -q >/dev/null 2>&1 || { echo "tests fail"; exit 1; }
echo PASS
