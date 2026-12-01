"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from decimal import Decimal
from ledger import split


class HiddenLedgerTest(unittest.TestCase):
    def assertExact(self, result, total):
        self.assertEqual(sum(Decimal(v) for v in result.values()), Decimal(total))

    def test_largest_remainder(self):
        result = split("100.00", {"ann": 1, "bob": 1, "cid": 1})
        self.assertEqual(result, {"ann": "33.34", "bob": "33.33", "cid": "33.33"})
        result = split("10.00", {"a": 1, "b": 1, "c": 1, "d": 1, "e": 1, "f": 1})
        self.assertEqual(result, {"a": "1.67", "b": "1.67", "c": "1.67", "d": "1.67", "e": "1.66", "f": "1.66"})
        result = split("1.00", {"x": 2, "y": 3, "z": 2})
        self.assertEqual(result, {"x": "0.29", "y": "0.43", "z": "0.28"})
        self.assertExact(result, "1.00")

    def test_ties_heavier_then_name(self):
        self.assertEqual(split("0.05", {"zed": 1, "amy": 1, "max": 2}), {"zed": "0.01", "amy": "0.01", "max": "0.03"})
        self.assertEqual(split("0.01", {"zed": 1, "amy": 1}), {"zed": "0.00", "amy": "0.01"})
        # Remainders 2, 2, 2 (sum of weights 6): the heavier weight takes the last cent, not the first name.
        self.assertEqual(split("0.02", {"a": 1, "b": 4, "c": 1}), {"a": "0.00", "b": "0.02", "c": "0.00"})

    def test_refund(self):
        result = split("-100.00", {"ann": 1, "bob": 1, "cid": 1})
        self.assertEqual(result, {"ann": "-33.34", "bob": "-33.33", "cid": "-33.33"})
        self.assertEqual(split("-0.01", {"a": 1, "b": 1}), {"a": "-0.01", "b": "0.00"})

    def test_zero_and_formats(self):
        self.assertEqual(split("0", {"a": 1, "b": 0}), {"a": "0.00", "b": "0.00"})
        self.assertEqual(split("-0.00", {"a": 1}), {"a": "0.00"})
        self.assertEqual(split("7", {"a": 1, "b": 1}, exponent=0), {"a": "4", "b": "3"})
        self.assertEqual(split("0.010", {"a": 1, "b": 2}, exponent=3), {"a": "0.003", "b": "0.007"})
        self.assertEqual(split("5", {"solo": 4, "ghost": 0}), {"solo": "5.00", "ghost": "0.00"})

    def test_large_amounts_are_exact(self):
        total = "92233720368547758.07"
        result = split(total, {"a": 1, "b": 1, "c": 1})
        self.assertExact(result, total)
        self.assertEqual(result["a"], "30744573456182586.03")

    def test_invalid(self):
        for args in (("1.005", {"a": 1}), (1.5, {"a": 1}), ("1e3", {"a": 1}), ("abc", {"a": 1}), (" 1", {"a": 1}),
                     ("1.", {"a": 1}), ("", {"a": 1}), ("10", {}), ("10", {"a": 0}), ("10", {"a": -1}),
                     ("10", {"a": True}), ("10", {"a": 1.0}), ("10", {"": 1})):
            with self.subTest(args=args), self.assertRaises(ValueError):
                split(*args)
        for exponent in (-1, 5, True, 2.0):
            with self.subTest(exponent=exponent), self.assertRaises(ValueError):
                split("1", {"a": 1}, exponent=exponent)
