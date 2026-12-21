`words.txt` contains English prose with punctuation, mixed case and apostrophes.
Write an executable shell script `solve.sh` (bash) that takes one argument, the path of a text file, and prints on stdout the 5 most frequent words, one per line, formatted exactly `<count> <word>`.
A word is a maximal run of ASCII letters `[A-Za-z]+`, compared case-insensitively and printed in lowercase (so `don't` counts as the two words `don` and `t`).
Order: count descending, then word ascending. Use only standard Unix tools (no Python in the script). It must work for any input file, not just `words.txt`. Run it on `words.txt` to check.
