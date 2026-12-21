import unittest
from shop.pricing import quote


class QuoteTest(unittest.TestCase):
    def test_small_order_pays_shipping(self):
        q = quote([("pen", 2), ("book", 1)])
        self.assertEqual((q["subtotal"], q["tax"], q["shipping"], q["total"]), (1799, 171, 490, 2460))

    def test_free_shipping(self):
        q = quote([("lamp", 1), ("gift", 1)])
        self.assertEqual((q["subtotal"], q["tax"], q["shipping"], q["total"]), (5999, 700, 0, 6699))

    def test_invalid(self):
        for lines in ([], [("pen", 0)], [("nope", 1)], [("pen", True)], [["pen", 1]]):
            with self.subTest(lines=lines), self.assertRaises(ValueError):
                quote(lines)


if __name__ == "__main__":
    unittest.main()
