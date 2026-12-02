#!/usr/bin/env bash
cat > "$1/roman.py" <<'PY'
import re
_V = [(1000, "M"), (900, "CM"), (500, "D"), (400, "CD"), (100, "C"), (90, "XC"), (50, "L"), (40, "XL"), (10, "X"), (9, "IX"), (5, "V"), (4, "IV"), (1, "I")]


def to_roman(n):
    if type(n) is not int:
        raise TypeError("int required")
    if not 1 <= n <= 3999:
        raise ValueError("range")
    out = ""
    for v, s in _V:
        while n >= v:
            out += s
            n -= v
    return out


_RE = re.compile(r"^M{0,3}(CM|CD|D?C{0,3})(XC|XL|L?X{0,3})(IX|IV|V?I{0,3})$")


def from_roman(s):
    if not isinstance(s, str):
        raise TypeError("str required")
    if not s or not _RE.match(s):
        raise ValueError(s)
    total, i = 0, 0
    for v, t in _V:
        while s.startswith(t, i):
            total += v
            i += len(t)
    return total
PY
