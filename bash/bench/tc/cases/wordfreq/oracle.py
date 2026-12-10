"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from wordfreq import top_words


class HiddenWordFreqTest(unittest.TestCase):
    def test_ties_sorted_by_word(self):
        self.assertEqual(top_words("pear apple fig apple fig pear", 3), [("apple", 2), ("fig", 2), ("pear", 2)])

    def test_apostrophes(self):
        self.assertEqual(top_words("Don't stop 'tis the dogs' rock'n'roll don't", 10),
                         [("don't", 2), ("dogs", 1), ("rock'n'roll", 1), ("stop", 1), ("the", 1), ("tis", 1)])
        self.assertEqual(top_words("'' ' a''b", 5), [("a", 1), ("b", 1)])

    def test_bounds(self):
        self.assertEqual(top_words("a b", 0), [])
        self.assertEqual(top_words("a b", 9), [("a", 1), ("b", 1)])
        self.assertEqual(top_words("123 -- ?", 3), [])
        for n in (-1, 1.0, True, "2", None):
            with self.subTest(n=n), self.assertRaises(ValueError):
                top_words("a", n)
