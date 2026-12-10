import re
from collections import Counter

WORD = re.compile(r"[a-z]+(?:'[a-z]+)*")


def top_words(text, n):
    if isinstance(n, bool) or not isinstance(n, int) or n < 0:
        raise ValueError("n must be a non-negative int")
    counts = Counter(WORD.findall(text.lower()))
    return sorted(counts.items(), key=lambda item: (-item[1], item[0]))[:n]
