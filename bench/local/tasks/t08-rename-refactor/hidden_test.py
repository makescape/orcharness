import os, sys, unittest
sys.path.insert(0, os.environ["WORKDIR"])
from shop import compute_order_total, calc_total_price_cached
from shop.cart import Cart
from shop.invoice import render
from shop.report import summary


class H(unittest.TestCase):
    def test_all(self):
        self.assertEqual(compute_order_total([(10, 2), (5, 1)]), 25)
        self.assertEqual(compute_order_total([(10, 1)], 0.2), 12.0)
        self.assertEqual(calc_total_price_cached("hidden", [(2, 2)]), 4)
        c = Cart(); c.add(3, 3)
        self.assertEqual(c.total(), 9)
        self.assertIn("TOTAL: 12.00", render([(10, 1)], 0.2))
        self.assertEqual(summary({"z": [(2, 1)]}), {"z": 2})
