#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
cmp -s "$T/repo/test_inventory.py" "$W/test_inventory.py" || { echo "test_inventory.py modified"; exit 1; }
cmp -s "$T/repo/README.md" "$W/README.md" || { echo "README.md modified"; exit 1; }
for f in $(cd "$W" && find . -type f -not -path './__pycache__/*' -not -name '*.pyc' | sort); do
  case "$f" in ./.gitignore|./inventory.py|./test_extra.py|./test_inventory.py|./README.md) ;; *) echo "unexpected file $f"; exit 1;; esac
done
cd "$W" && python3 -B -m unittest -q >/dev/null 2>&1 || { echo "visible tests fail"; exit 1; }
python3 -B -c 'import sys, unittest, test_extra; sys.exit(not unittest.defaultTestLoader.loadTestsFromModule(test_extra).countTestCases())' \
  >/dev/null 2>&1 || { echo "test_extra.py has no test"; exit 1; }
python3 -B - "$T/oracle.py" <<'PY' || exit 1
import io, os, sys, unittest
sys.path.insert(0, os.getcwd())
ns = {"__name__": "acceptance"}
exec(compile(open(sys.argv[1]).read(), "oracle.py", "exec"), ns)
suite = unittest.defaultTestLoader.loadTestsFromTestCase(ns["HiddenInventoryTest"])
s = io.StringIO(); r = unittest.TextTestRunner(stream=s).run(suite)
if not r.wasSuccessful(): print("hidden oracle fails"); sys.exit(1)
PY
echo PASS
