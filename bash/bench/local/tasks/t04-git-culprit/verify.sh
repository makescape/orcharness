#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; bash "$T/setup.sh" "$TMP/o"
cd "$W" || exit 1
exp="$(git -C "$TMP/o" log --format=%H --grep='tidy imports' | head -1)"
got="$(tr -d '[:space:]' < culprit.txt 2>/dev/null)"
[ "$got" = "$exp" ] || { echo "wrong culprit"; exit 1; }
orig="$(cat "$TMP/o/.git/bench_head")"
git merge-base --is-ancestor "$orig" HEAD || { echo "history rewritten"; exit 1; }
[ "$(git rev-parse HEAD)" != "$orig" ] || { echo "no new commit"; exit 1; }
diff -r -x __pycache__ "$TMP/o/tests" tests >/dev/null || { echo "tests modified"; exit 1; }
[ -z "$(git status --porcelain --untracked-files=no -- calc.py tests)" ] || { echo "uncommitted fix"; exit 1; }
python3 -m unittest discover -s tests >/dev/null 2>&1 || { echo "tests fail"; exit 1; }
echo PASS
