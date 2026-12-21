# top_words

`top_words(text: str, n: int) -> list[tuple[str, int]]` returns the `n` most frequent words of `text`.

- A word is a run of ASCII letters, optionally joined by single apostrophes inside it: `don't` and
  `rock'n'roll` are one word each; an apostrophe at the start or end of a run is not part of the word
  (`'tis` → `tis`, `dogs'` → `dogs`). Everything else separates words.
- Words are compared lowercase and returned lowercase.
- Order: count descending, then word ascending.
- Fewer than `n` distinct words: return them all. `n == 0`: return `[]`.
- `n` that is not an `int` (a `bool` is not accepted) or is negative raises `ValueError`.
