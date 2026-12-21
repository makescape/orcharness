#!/usr/bin/env bash
cd "$1" && python3 - <<'PY'
s = open("stats.py").read()
s = s.replace("    xs = list(xs)\n    return sum(xs) / len(xs)", "    xs = list(xs)\n    if not xs:\n        raise ValueError('empty')\n    return sum(xs) / len(xs)")
s = s.replace("    return xs[len(xs) // 2]", "    n = len(xs)\n    return xs[n // 2] if n % 2 else (xs[n // 2 - 1] + xs[n // 2]) / 2")
s = s.replace("        if best is None or c > counts[best]:", "        if best is None or c > counts[best] or (c == counts[best] and x < best):")
s = s.replace("/ len(xs)) ** 0.5", "/ (len(xs) - 1)) ** 0.5")
open("stats.py", "w").write(s)
PY
