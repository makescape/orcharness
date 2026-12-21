import unittest

from ledger.invoice import invoice_total, line_total
from ledger.money import to_amount
from ledger.report import format_total


class LedgerTest(unittest.TestCase):
    def test_amount(self):
        self.assertAlmostEqual(to_amount("12.34"), 12.34)

    def test_line(self):
        self.assertAlmostEqual(line_total(3, "0.10"), 0.30)

    def test_invoice(self):
        self.assertAlmostEqual(invoice_total([(2, "1.50"), (1, "0.25")]), 3.25)

    def test_report(self):
        self.assertEqual(format_total(3.25), "Total: 3.25 EUR")


if __name__ == "__main__":
    unittest.main()
