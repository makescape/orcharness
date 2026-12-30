"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from invoice import invoice_total


class HiddenRoundingTest(unittest.TestCase):
    def test_each_line_is_rounded_up(self):
        self.assertEqual(invoice_total([(1, 101, 20)]), 122)
        self.assertEqual(invoice_total([(1, 101, 20)] * 3), 366)
        self.assertEqual(invoice_total([(1, 1, 1), (1, 1, 1)]), 4)

    def test_an_exact_tax_stays_exact(self):
        self.assertEqual(invoice_total([(5, 100, 20)]), 600)
