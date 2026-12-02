import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit.money import format_money, percent_of, round_money, sum_money, to_decimal  # noqa: E402


class MoneyTest(unittest.TestCase):
    def test_round_half_up(self):
        self.assertEqual(round_money("2.675"), Decimal("2.68"))
        self.assertEqual(round_money("-2.675"), Decimal("-2.68"))

    def test_floats_rejected(self):
        with self.assertRaises(TypeError):
            to_decimal(1.5)

    def test_percent_of(self):
        self.assertEqual(percent_of("19.99", 10), Decimal("2.00"))

    def test_format_and_sum(self):
        self.assertEqual(format_money(Decimal("3.5"), "EUR"), "3.50 EUR")
        self.assertEqual(sum_money(["0.10", "0.20", "0.30"]), Decimal("0.60"))


if __name__ == "__main__":
    unittest.main()
