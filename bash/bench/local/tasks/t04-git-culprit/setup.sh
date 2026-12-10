#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W/tests"; cd "$W"
n=0
cm() { n=$((n+1)); GIT_AUTHOR_DATE="2026-11-0${n}T10:00:00Z" GIT_COMMITTER_DATE="2026-11-0${n}T10:00:00Z" git commit -q "$@"; }
git init -q -b main . ; git config user.name "Bench"; git config user.email "bench@example.invalid"; git config commit.gpgsign false
cat > tests/test_calc.py <<'PY'
import os, sys, unittest
sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from calc import average, clamp, percent


class T(unittest.TestCase):
    def test_average(self):
        self.assertEqual(average([1, 2]), 1.5)
        self.assertEqual(average([4]), 4)

    def test_clamp(self):
        self.assertEqual(clamp(5, 0, 3), 3)
        self.assertEqual(clamp(-1, 0, 3), 0)

    def test_percent(self):
        self.assertEqual(percent(1, 4), 25.0)


if __name__ == "__main__":
    unittest.main()
PY
cat > calc.py <<'PY'
def average(xs):
    return sum(xs) / len(xs)
PY
git add -A; cm -m "feat: average"
cat >> calc.py <<'PY'


def clamp(x, lo, hi):
    return max(lo, min(hi, x))
PY
cm -am "feat: clamp"
cat >> calc.py <<'PY'


def percent(part, whole):
    return 100.0 * part / whole
PY
cm -am "feat: percent"
echo "# calc helpers" > README.md; git add -A; cm -m "docs: readme"
python3 - <<'PY'
s = open("calc.py").read()
s = s.replace("return sum(xs) / len(xs)", "return sum(xs) // len(xs)")
open("calc.py", "w").write("import math\n\n" + s)
PY
cm -am "chore: tidy imports"
echo "def noop():
    return None" >> calc.py; cm -am "feat: noop"
echo "calc helpers for the bench." >> README.md; cm -am "docs: more readme"
git rev-parse HEAD > .git/bench_head
