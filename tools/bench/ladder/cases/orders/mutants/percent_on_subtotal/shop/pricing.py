from fractions import Fraction

from .catalog import PRODUCTS
from .tax import half_up, line_tax

SHIPPING = 490
FREE_SHIPPING_FROM = 5000


def _lines(lines):
    if not isinstance(lines, list) or not lines:
        raise ValueError("an order needs at least one line")
    checked = []
    for line in lines:
        if not isinstance(line, tuple) or len(line) != 2:
            raise ValueError(f"not a (sku, quantity) pair: {line!r}")
        sku, quantity = line
        if sku not in PRODUCTS:
            raise ValueError(f"unknown sku {sku!r}")
        if not isinstance(quantity, int) or isinstance(quantity, bool) or quantity < 1:
            raise ValueError(f"bad quantity for {sku!r}: {quantity!r}")
        _, unit, category = PRODUCTS[sku]
        checked.append((unit * quantity, category))
    return checked


def _whole(value, low, high=None):
    return isinstance(value, int) and not isinstance(value, bool) and value >= low and (high is None or value <= high)


def _discounts(prices, coupon):
    if coupon is None:
        return [0] * len(prices)
    if not isinstance(coupon, dict) or len(coupon) != 1:
        raise ValueError("a coupon has exactly one of percent or amount")
    if "percent" in coupon:
        percent = coupon["percent"]
        if not _whole(percent, 1, 100):
            raise ValueError("percent must be an int from 1 to 100")
        total = half_up(Fraction(sum(prices) * percent, 100))
        return [total] + [0] * (len(prices) - 1)
    if "amount" in coupon:
        amount = coupon["amount"]
        if not _whole(amount, 1):
            raise ValueError("amount must be an int >= 1")
        subtotal = sum(prices)
        spread = min(amount, subtotal)
        shares = [spread * price // subtotal for price in prices]
        left = spread - sum(shares)
        order = sorted(range(len(prices)), key=lambda i: (-(spread * prices[i] % subtotal), i))
        for i in order[:left]:
            shares[i] += 1
        return shares
    raise ValueError("a coupon has exactly one of percent or amount")


def quote(lines, coupon=None):
    priced = _lines(lines)
    prices = [price for price, _ in priced]
    discounts = _discounts(prices, coupon)
    net = [(price - discount, category) for (price, category), discount in zip(priced, discounts)]
    subtotal = sum(price for price, _ in net)
    tax = sum(line_tax(price, category) for price, category in net)
    # The threshold is read before any discount (turn 3).
    shipping = 0 if sum(prices) >= FREE_SHIPPING_FROM else SHIPPING
    return {"subtotal": subtotal, "discount": sum(discounts), "tax": tax, "shipping": shipping,
            "total": subtotal + tax + shipping}
