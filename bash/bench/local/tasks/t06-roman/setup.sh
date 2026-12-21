#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W"
cat > "$W/README.md" <<'MD'
# roman

Implement `roman.py` (standard library only) with two functions:

- `to_roman(n)`: convert an integer 1..3999 to its canonical Roman numeral (subtractive notation: IV, IX, XL, XC, CD, CM).
  Raise `ValueError` if `n` is outside 1..3999. Raise `TypeError` if `n` is not an `int` (floats, strings and bools are rejected).
- `from_roman(s)`: convert an UPPERCASE canonical Roman numeral back to an int.
  Raise `ValueError` for anything that is not the canonical numeral of a number in 1..3999 (empty string, lowercase, `IIII`, `VX`, `IC`, `MMMM`, `IIX`, ...).
  Raise `TypeError` if `s` is not a `str`.

`from_roman(to_roman(n)) == n` must hold for every n in 1..3999.
MD
