# slugify

`slugify(text: str) -> str` turns a title into a URL slug:

1. Letters with accents lose them (`é` → `e`, `Ç` → `c`); `ß` becomes `ss`.
2. Everything is lowercase.
3. Each run of characters that are not ASCII letters or digits becomes a single `-`.
4. No `-` at the start or at the end.
5. A title with nothing left becomes `n-a`.
6. A value that is not a `str` raises `TypeError`.
