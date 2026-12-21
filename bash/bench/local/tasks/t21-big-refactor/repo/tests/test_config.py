import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit import CONFIG, Shop  # noqa: E402


class ConfigTest(unittest.TestCase):
    def tearDown(self):
        CONFIG.reset()

    def test_defaults(self):
        self.assertEqual(CONFIG.currency, "EUR")
        self.assertEqual(CONFIG.tax_rate_for("food"), Decimal("0.055"))
        self.assertEqual(CONFIG.tax_rate_for("toys"), Decimal("0.20"))

    def test_currency_change(self):
        CONFIG.currency = "USD"
        self.assertEqual(Shop().format_money(Decimal("2")), "2.00 USD")

    def test_load_from_dict(self):
        CONFIG.load({"low_stock_threshold": 1, "tax_rates": {"toys": "0.1"}})
        self.assertEqual(CONFIG.low_stock_threshold, 1)
        self.assertEqual(CONFIG.tax_rate_for("toys"), Decimal("0.1"))
        self.assertEqual(CONFIG.tax_rate_for("food"), Decimal("0.20"))

    def test_unknown_setting_rejected(self):
        with self.assertRaises(ValueError):
            CONFIG.load({"curency": "USD"})


if __name__ == "__main__":
    unittest.main()
