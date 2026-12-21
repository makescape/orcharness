"""Money helpers. All amounts are ``Decimal``; floats are refused."""

from decimal import ROUND_HALF_UP, Decimal, InvalidOperation

CENT = Decimal("0.01")


def to_decimal(value):
    """Convert an int, a str or a Decimal to Decimal. Floats are rejected
    because they cannot represent most prices exactly."""
    if isinstance(value, bool) or isinstance(value, float):
        raise TypeError("money amounts must not be floats: %r" % (value,))
    if isinstance(value, Decimal):
        return value
    try:
        return Decimal(str(value).strip())
    except InvalidOperation:
        raise ValueError("not a money amount: %r" % (value,)) from None


def round_money(amount):
    """Round to the cent, halves away from zero."""
    return to_decimal(amount).quantize(CENT, rounding=ROUND_HALF_UP)


def percent_of(amount, pct):
    """``pct`` percent of ``amount``, rounded to the cent."""
    return round_money(to_decimal(amount) * to_decimal(pct) / 100)


def format_money(amount, currency):
    """``format_money(Decimal("3.5"), "EUR") == "3.50 EUR"``."""
    return "%s %s" % (round_money(amount), currency)


def sum_money(amounts):
    total = Decimal("0")
    for amount in amounts:
        total += to_decimal(amount)
    return round_money(total)
