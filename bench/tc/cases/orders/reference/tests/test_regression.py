import unittest
from shop.pricing import quote


class FreeShippingBeforeDiscountTest(unittest.TestCase):
    def test_threshold_reads_pre_discount_subtotal(self):
        q = quote([("lamp", 1), ("pen", 7)], {"percent": 10})
        self.assertEqual(q["shipping"], 0)


if __name__ == "__main__":
    unittest.main()
