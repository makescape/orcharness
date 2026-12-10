import unittest
from wordfreq import top_words


class WordFreqTest(unittest.TestCase):
    def test_basic(self):
        self.assertEqual(top_words("b a b c b a", 2), [("b", 3), ("a", 2)])

    def test_case(self):
        self.assertEqual(top_words("Dog dog DOG cat", 1), [("dog", 3)])


if __name__ == "__main__":
    unittest.main()
