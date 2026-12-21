from fractions import Fraction

RATES = {"standard": Fraction(20, 100), "reduced": Fraction(55, 1000), "exempt": Fraction(0)}


def half_up(value):
    """Rounds a non-negative Fraction of cents to the nearest cent, halves up."""
    return int(value + Fraction(1, 2)) if value >= 0 else -int(-value + Fraction(1, 2))


def line_tax(price, category):
    return half_up(price * RATES[category])
