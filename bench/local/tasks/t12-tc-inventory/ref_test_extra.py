import unittest
from inventory import apply_batch, summarize


class BoundaryTest(unittest.TestCase):
    def test_intermediate_negative_is_rejected(self):
        ops = [{"product": "tea", "delta": -1}, {"product": "tea", "delta": 5}]
        with self.assertRaises(ValueError):
            apply_batch({"tea": 0}, ops)

    def test_empty_batch_returns_a_copy(self):
        stock = {"tea": 1}
        out = apply_batch(stock, [])
        self.assertEqual(out, stock)
        self.assertIsNot(out, stock)

    def test_bools_are_rejected(self):
        with self.assertRaises(ValueError):
            apply_batch({"tea": True}, [])
        with self.assertRaises(ValueError):
            summarize({"tea": 1}, {"tea": False})


if __name__ == "__main__":
    unittest.main()
