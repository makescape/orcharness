#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W/tests"
cat > "$W/stats.py" <<'PY'
"""Small statistics helpers. Pure Python, no dependencies."""


def mean(xs):
    """Arithmetic mean. Raises ValueError on an empty sequence."""
    xs = list(xs)
    return sum(xs) / len(xs)


def median(xs):
    """Median. For an even number of items, the mean of the two middle items.
    Raises ValueError on an empty sequence."""
    xs = sorted(xs)
    if not xs:
        raise ValueError("empty")
    return xs[len(xs) // 2]


def mode(xs):
    """Most frequent value. If several values tie, return the smallest one.
    Raises ValueError on an empty sequence."""
    xs = list(xs)
    if not xs:
        raise ValueError("empty")
    counts = {}
    for x in xs:
        counts[x] = counts.get(x, 0) + 1
    best = None
    for x, c in counts.items():
        if best is None or c > counts[best]:
            best = x
    return best


def stdev(xs):
    """Sample standard deviation (divide by n - 1). Needs at least 2 items,
    otherwise raises ValueError."""
    xs = list(xs)
    if len(xs) < 2:
        raise ValueError("need two items")
    m = mean(xs)
    return (sum((x - m) ** 2 for x in xs) / len(xs)) ** 0.5
PY
cat > "$W/tests/test_stats.py" <<'PY'
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
import stats  # noqa: E402


class T(unittest.TestCase):
    def test_mean(self):
        self.assertEqual(stats.mean([1, 2, 3, 4]), 2.5)

    def test_mean_empty(self):
        with self.assertRaises(ValueError):
            stats.mean([])

    def test_median_odd(self):
        self.assertEqual(stats.median([3, 1, 2]), 2)

    def test_median_even(self):
        self.assertEqual(stats.median([4, 1, 3, 2]), 2.5)

    def test_mode_tie(self):
        self.assertEqual(stats.mode([3, 1, 3, 1, 2]), 1)

    def test_stdev(self):
        self.assertAlmostEqual(stats.stdev([2, 4, 4, 4, 5, 5, 7, 9]), 2.138089935, places=6)

    def test_stdev_short(self):
        with self.assertRaises(ValueError):
            stats.stdev([1])


if __name__ == "__main__":
    unittest.main()
PY
