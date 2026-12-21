#!/usr/bin/env bash
set -u
W="$1"; T="$(cd "$(dirname "$0")" && pwd)"
TMP="$(mktemp -d)"; bash "$T/setup.sh" "$TMP/o"
[ -x "$W/solve.sh" ] || { echo "solve.sh missing or not executable"; exit 1; }
for f in "$TMP/o/words.txt" "$T/extra1.txt" "$T/extra2.txt"; do
  exp="$(python3 - "$f" <<'PY'
import re, sys, collections
c = collections.Counter(w.lower() for w in re.findall(r"[A-Za-z]+", open(sys.argv[1]).read()))
for w, n in sorted(c.items(), key=lambda kv: (-kv[1], kv[0]))[:5]:
    print(n, w)
PY
)"
  got="$(cd "$W" && timeout 20 bash ./solve.sh "$f" 2>/dev/null)"
  [ "$got" = "$exp" ] || { echo "mismatch on $(basename "$f")"; exit 1; }
done
grep -qi 'python' "$W/solve.sh" && { echo "uses python"; exit 1; }
echo PASS
