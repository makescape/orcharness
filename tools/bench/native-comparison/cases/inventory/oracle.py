"""Independent acceptance tests, not copied into the agent's worktree."""
import copy
import unittest
from inventory import apply_batch, summarize


class HiddenInventoryTest(unittest.TestCase):
    def test_atomic_intermediate_failure(self):
        stock = {"tea": 2, "coffee": 1}
        ops = [{"product": "coffee", "delta": 3}, {"product": "tea", "delta": -3},
               {"product": "tea", "delta": 5}]
        before = copy.deepcopy((stock, ops))
        with self.assertRaises(ValueError):
            apply_batch(stock, ops)
        self.assertEqual((stock, ops), before)

    def test_empty_and_new_product(self):
        stock = {"tea": 0}
        result = apply_batch(stock, [])
        self.assertEqual(result, stock)
        self.assertIsNot(result, stock)
        self.assertEqual(apply_batch({}, [{"product": "new", "delta": 0}]), {"new": 0})

    def test_stock_validation(self):
        for stock in (None, [], {"": 1}, {1: 1}, {"x": True}, {"x": 1.0}, {"x": -1}, {"x": "2"}):
            with self.subTest(stock=stock):
                with self.assertRaises(ValueError):
                    apply_batch(stock, [])
                with self.assertRaises(ValueError):
                    summarize(stock, {"x": 1})

    def test_operation_validation(self):
        for ops in (None, {}, "ops", [None], [[]], [{}], [{"product": "x"}],
                    [{"product": "x", "delta": True}], [{"product": "x", "delta": 1.0}],
                    [{"product": "", "delta": 1}], [{"product": 1, "delta": 1}],
                    [{"product": "x", "delta": 1, "extra": 2}]):
            with self.subTest(ops=ops):
                with self.assertRaises(ValueError):
                    apply_batch({}, ops)

    def test_price_validation_including_extras_and_zero_stock(self):
        for prices in (None, [], {}, {"x": True}, {"x": -1}, {"x": 1.5},
                       {"x": 0, "unused": False}, {"x": 0, "": 2}, {"x": 0, 3: 2}):
            with self.subTest(prices=prices):
                with self.assertRaises(ValueError):
                    summarize({"x": 0}, prices)

    def test_exact_large_integers_and_no_mutation(self):
        stock, prices = {"x": 10**20, "y": 0}, {"x": 999, "y": 0, "extra": 0}
        before = copy.deepcopy((stock, prices))
        self.assertEqual(summarize(stock, prices),
                         {"units": 10**20, "valueCents": 999 * 10**20, "products": 1})
        self.assertEqual((stock, prices), before)
        self.assertEqual(summarize({}, {}), {"units": 0, "valueCents": 0, "products": 0})


if __name__ == "__main__":
    unittest.main()
