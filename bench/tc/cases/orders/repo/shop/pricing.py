from .catalog import PRODUCTS
from .tax import line_tax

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


def quote(lines):
    priced = _lines(lines)
    subtotal = sum(price for price, _ in priced)
    tax = sum(line_tax(price, category) for price, category in priced)
    shipping = 0 if subtotal >= FREE_SHIPPING_FROM else SHIPPING
    return {"subtotal": subtotal, "tax": tax, "shipping": shipping, "total": subtotal + tax + shipping}
