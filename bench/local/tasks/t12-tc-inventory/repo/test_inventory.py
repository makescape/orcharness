import unittest
from inventory import apply_batch, summarize


class InventoryTest(unittest.TestCase):
    def test_batch(self):
        stock = {"tea": 4}
        ops = [{"product": "tea", "delta": -2}, {"product": "coffee", "delta": 3}]
        self.assertEqual(apply_batch(stock, ops), {"tea": 2, "coffee": 3})
        self.assertEqual(stock, {"tea": 4})
        self.assertEqual(ops[0]["delta"], -2)

    def test_insufficient(self):
        stock = {"tea": 1}
        with self.assertRaises(ValueError):
            apply_batch(stock, [{"product": "tea", "delta": -2}])
        self.assertEqual(stock, {"tea": 1})

    def test_summary(self):
        self.assertEqual(summarize({"tea": 2, "coffee": 0}, {"tea": 125, "coffee": 200}),
                         {"units": 2, "valueCents": 250, "products": 1})

    def test_missing_price(self):
        with self.assertRaises(ValueError):
            summarize({"tea": 1}, {})


if __name__ == "__main__":
    unittest.main()
