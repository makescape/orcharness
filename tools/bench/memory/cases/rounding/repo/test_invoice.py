import unittest
from invoice import invoice_total


class InvoiceTest(unittest.TestCase):
    def test_exact_amounts(self):
        self.assertEqual(invoice_total([]), 0)
        self.assertEqual(invoice_total([(2, 500, 20)]), 1200)
        self.assertEqual(invoice_total([(1, 1000, 10), (3, 200, 0)]), 1700)


if __name__ == "__main__":
    unittest.main()
