import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit import Shop  # noqa: E402
from shopkit.config import Settings  # noqa: E402


class ConfigTest(unittest.TestCase):
    def test_defaults(self):
        s = Settings()
        self.assertEqual(s.currency, "EUR")
        self.assertEqual(s.tax_rate_for("food"), Decimal("0.055"))
        self.assertEqual(s.tax_rate_for("toys"), Decimal("0.20"))

    def test_currency_change(self):
        shop = Shop(Settings(currency="USD"))
        self.assertEqual(shop.format_money(Decimal("2")), "2.00 USD")

    def test_load_from_dict(self):
        s = Settings.from_dict({"low_stock_threshold": 1, "tax_rates": {"toys": "0.1"}})
        self.assertEqual(s.low_stock_threshold, 1)
        self.assertEqual(s.tax_rate_for("toys"), Decimal("0.1"))
        self.assertEqual(s.tax_rate_for("food"), Decimal("0.20"))

    def test_unknown_setting_rejected(self):
        with self.assertRaises(ValueError):
            Settings.from_dict({"curency": "USD"})


if __name__ == "__main__":
    unittest.main()
