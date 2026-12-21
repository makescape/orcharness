"""Hidden acceptance tests of the final state after the three turns, never copied into the agent's worktree."""
import unittest
from shop.pricing import quote


def view(q):
    return (q["subtotal"], q["discount"], q["tax"], q["shipping"], q["total"])


class HiddenOrdersTest(unittest.TestCase):
    def test_no_coupon_unchanged(self):
        self.assertEqual(view(quote([("pen", 2), ("book", 1)])), (1799, 0, 171, 490, 2460))
        self.assertEqual(view(quote([("lamp", 1), ("gift", 1)], None)), (5999, 0, 700, 0, 6699))

    def test_percent_per_line_then_tax(self):
        # pen 250 → 25 off; book 1299 → 129.9 → 130 off; bread 375×3 = 1125 → 112.5 → 113 off (half up, per line).
        q = quote([("pen", 1), ("book", 1), ("bread", 3)], {"percent": 10})
        self.assertEqual(view(q), (2406, 268, 45 + 64 + 56, 490, 2406 + 165 + 490))
        self.assertEqual(view(quote([("pen", 1)], {"percent": 100})), (0, 250, 0, 490, 490))

    def test_amount_spread_by_largest_remainder(self):
        # 1000 off over 3499 + 2500 + 250: shares 559.9 / 400.06 / 40.01 → 559, 400, 40, the last cent to the lamp.
        q = quote([("lamp", 1), ("gift", 1), ("pen", 1)], {"amount": 1000})
        self.assertEqual(q["discount"], 1000)
        self.assertEqual(q["subtotal"], 6249 - 1000)
        self.assertEqual(q["tax"], 588 + 0 + 42)
        # A single cent over two equal lines is not lost (which line takes it is not observable here).
        q = quote([("pen", 1), ("pen", 1)], {"amount": 1})
        self.assertEqual((q["subtotal"], q["tax"]), (499, 50 + 50))

    def test_amount_capped(self):
        self.assertEqual(view(quote([("pen", 2)], {"amount": 9999})), (0, 500, 0, 490, 490))

    def test_shipping_threshold_before_discount(self):
        self.assertEqual(quote([("lamp", 1), ("pen", 7)], {"percent": 10})["shipping"], 0)
        self.assertEqual(quote([("gift", 2)], {"amount": 4000})["shipping"], 0)
        self.assertEqual(quote([("lamp", 1)], {"percent": 5})["shipping"], 490)

    def test_coupon_validation(self):
        for coupon in ({}, {"percent": 0}, {"percent": 101}, {"percent": 10.0}, {"percent": True},
                       {"amount": 0}, {"amount": -5}, {"amount": "100"}, {"percent": 10, "amount": 100},
                       {"code": "X"}, ["percent", 10], "SAVE10"):
            with self.subTest(coupon=coupon), self.assertRaises(ValueError):
                quote([("pen", 1)], coupon)
