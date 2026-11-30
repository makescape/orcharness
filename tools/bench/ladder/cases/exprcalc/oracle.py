"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from fractions import Fraction
from calc import CalcError, EvalError, ParseError, evaluate


class HiddenCalcTest(unittest.TestCase):
    def test_precedence_and_associativity(self):
        for expr, value in {"-2^2": -4, "2^3^2": 512, "2^-1": Fraction(1, 2), "-(2)^2": -4, "(-2)^2": 4,
                            "10 - 4 - 3": 3, "64 / 4 / 2": 8, "2 * -3": -6, "--3": 3, "+-+2": -2,
                            "2^-2^2": Fraction(1, 16), "1 - -1": 2}.items():
            with self.subTest(expr=expr):
                self.assertEqual(evaluate(expr), value)

    def test_exact_numbers(self):
        self.assertEqual(evaluate("0.1 + 0.2"), Fraction(3, 10))
        self.assertEqual(evaluate("1 / 3 * 3"), 1)
        self.assertIsInstance(evaluate("4"), Fraction)
        self.assertEqual(evaluate("x / y", {"x": Fraction(1, 3), "y": 2}), Fraction(1, 6))
        self.assertEqual(evaluate("2^100"), 2**100)

    def test_functions(self):
        self.assertEqual(evaluate("abs(-3) + min(4, 2, 9) - max (1)"), 4)
        self.assertEqual(evaluate("max(1, 2) ^ 2"), 4)
        self.assertEqual(evaluate("-abs(2)^2"), -4)

    def test_parse_positions(self):
        for expr, position in {"1 +": 3, "(1": 2, ")": 0, "1 2": 2, "1.": 1, "": 0, "2 $ 3": 2, "min()": 4,
                               "1/0 +": 5, "1 2 $": 2, "abs(1,)": 6, "  ": 2, "2 ^": 3, "(1))": 3,
                               "f(1 2)": 4, "3 x": 2, ".5": 0}.items():
            with self.subTest(expr=expr):
                with self.assertRaises(ParseError) as caught:
                    evaluate(expr)
                self.assertEqual(caught.exception.position, position)
                self.assertIsInstance(caught.exception, CalcError)

    def test_eval_positions(self):
        for expr, position, variables in (("1/0 + 1/0", 1, {}), ("4 / (2 - 2)", 2, {}), ("2^0.5", 1, {}),
                                          ("0^-1", 1, {}), ("foo(1)", 0, {}), ("abs(1, 2)", 0, {}),
                                          ("1 + y", 4, {"x": 1}), ("x(1)", 0, {"x": 1}),
                                          ("foo(1/0)", 0, {}), ("max(1, 1/0)", 8, {})):
            with self.subTest(expr=expr):
                with self.assertRaises(EvalError) as caught:
                    evaluate(expr, variables)
                self.assertEqual(caught.exception.position, position)

    def test_variables_validated_first(self):
        for variables in ({"x": True}, {"x": 1.5}, {"x": "1"}):
            with self.subTest(variables=variables), self.assertRaises(ValueError):
                evaluate(")", variables)
        self.assertEqual(evaluate("0^0"), 1)
