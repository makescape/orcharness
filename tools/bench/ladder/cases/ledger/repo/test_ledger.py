import unittest
from ledger import split


class SplitTest(unittest.TestCase):
    def test_even(self):
        self.assertEqual(split("30.00", {"ann": 1, "bob": 1, "cid": 1}), {"ann": "10.00", "bob": "10.00", "cid": "10.00"})

    def test_weights(self):
        self.assertEqual(split("100", {"ann": 3, "bob": 1}), {"ann": "75.00", "bob": "25.00"})


if __name__ == "__main__":
    unittest.main()
