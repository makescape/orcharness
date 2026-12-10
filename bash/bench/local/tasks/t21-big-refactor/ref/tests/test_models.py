import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit.models import Item, Order, OrderLine, normalize_sku  # noqa: E402


class ModelsTest(unittest.TestCase):
    def test_sku_normalized(self):
        self.assertEqual(Item(" ab-1 ", "Pen", "1.20").sku, "AB-1")
        self.assertEqual(normalize_sku("x9"), "X9")

    def test_negative_price_rejected(self):
        with self.assertRaises(ValueError):
            Item("A", "Bad", "-1")

    def test_line_total_and_lookup(self):
        order = Order("O0001", "ann", [OrderLine("A", 3, Decimal("0.335"))])
        self.assertEqual(order.lines[0].total, Decimal("1.01"))
        self.assertIs(order.line_for(" a"), order.lines[0])
        self.assertIsNone(order.line_for("B"))
        self.assertEqual(order.item_count, 3)


if __name__ == "__main__":
    unittest.main()
