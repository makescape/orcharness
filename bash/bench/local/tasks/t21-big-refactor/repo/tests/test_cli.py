import io
import json
import os
import shutil
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit.cli import main  # noqa: E402
from shopkit.config import CONFIG  # noqa: E402

CATALOG = {
    "settings": {"currency": "USD", "low_stock_threshold": 4},
    "items": [
        {"sku": "PEN", "name": "Blue pen", "price": "1.50", "category": "office", "stock": 100},
        {"sku": "TEA", "name": "Green tea", "price": "4.20", "category": "food", "stock": 5},
    ],
    "orders": [{"customer": "ann", "lines": [["TEA", 2], ["PEN", 1]]}],
}


class CliTest(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.mkdtemp()
        self.path = os.path.join(self.dir, "catalog.json")
        with open(self.path, "w") as f:
            json.dump(CATALOG, f)

    def tearDown(self):
        shutil.rmtree(self.dir)
        CONFIG.reset()

    def run_cli(self, *args):
        out = io.StringIO()
        code = main(["--catalog", self.path, *args], out=out)
        return code, out.getvalue()

    def test_item(self):
        self.assertEqual(self.run_cli("item", "pen"), (0, "PEN  Blue pen  1.50 USD  office  stock=99\n"))

    def test_unknown_item(self):
        self.assertEqual(self.run_cli("item", "nope"), (1, "unknown item: NOPE\n"))

    def test_low_stock(self):
        self.assertEqual(self.run_cli("stock", "--low"), (0, "TEA  3\n"))

    def test_sales_report(self):
        code, text = self.run_cli("report", "sales")
        self.assertEqual(code, 0)
        self.assertIn("food      2         8.40", text)

    def test_order(self):
        code, text = self.run_cli("order", "bob", "PEN:2", "--code", "WELCOME10")
        self.assertEqual(code, 0)
        self.assertEqual(text.splitlines()[-1], "total     3.30 USD")

    def test_order_error(self):
        self.assertEqual(self.run_cli("order", "bob", "TEA:9"),
                         (2, "error: not enough stock for TEA: requested 9, available 3\n"))


if __name__ == "__main__":
    unittest.main()
