import unittest
from ledger import total
class TestLedger(unittest.TestCase):
    def test_empty(self): self.assertEqual(total([]), 0)
    def test_signed(self): self.assertEqual(total([3, -2, 4]), 5)
