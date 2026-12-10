#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
cd "$W" || exit 1
if grep -rIE --exclude-dir=__pycache__ --exclude-dir=.git '(^|[^A-Za-z0-9_])calc_total_price([^A-Za-z0-9_]|$)' . ; then echo "old name still present"; exit 1; fi
n=$(grep -rIlE --exclude-dir=__pycache__ --exclude-dir=.git 'compute_order_total' . | wc -l)
[ "$n" -ge 7 ] || { echo "new name in only $n files"; exit 1; }
grep -rqI --exclude-dir=__pycache__ 'calc_total_price_cached' shop || { echo "cached name lost"; exit 1; }
grep -rqI 'compute_order_total' README.md docs || { echo "docs not updated"; exit 1; }
python3 -m unittest discover -s tests >/dev/null 2>&1 || { echo "visible tests fail"; exit 1; }
WORKDIR="$W" python3 -m unittest discover -s "$T" -p hidden_test.py 2>&1 | tail -3 | grep -q '^OK' || { echo "hidden tests fail"; exit 1; }
echo PASS
