import unittest
from fractions import Fraction
from calc import ParseError, evaluate


class CalcTest(unittest.TestCase):
    def test_arithmetic(self):
        self.assertEqual(evaluate("1 + 2 * 3"), 7)
        self.assertEqual(evaluate("(1 + 2) * 3"), 9)
        self.assertEqual(evaluate("7 / 2"), Fraction(7, 2))

    def test_variables_and_functions(self):
        self.assertEqual(evaluate("x * max(2, y)", {"x": 3, "y": 5}), 15)

    def test_parse_error(self):
        with self.assertRaises(ParseError):
            evaluate("1 +")


if __name__ == "__main__":
    unittest.main()
