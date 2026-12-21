#!/usr/bin/env bash
set -eu
W="$1"; mkdir -p "$W/shop" "$W/tests" "$W/docs"
cat > "$W/shop/__init__.py" <<'PY'
from .pricing import calc_total_price, calc_total_price_cached

__all__ = ["calc_total_price", "calc_total_price_cached"]
PY
cat > "$W/shop/pricing.py" <<'PY'
_cache = {}


def calc_total_price(items, tax_rate=0.0):
    """Return the total price of `items` (a list of (unit_price, qty)) including tax."""
    net = sum(p * q for p, q in items)
    return round(net * (1 + tax_rate), 2)


def calc_total_price_cached(key, items, tax_rate=0.0):
    if key not in _cache:
        _cache[key] = calc_total_price(items, tax_rate)
    return _cache[key]
PY
cat > "$W/shop/cart.py" <<'PY'
from shop.pricing import calc_total_price


class Cart:
    def __init__(self):
        self.items = []

    def add(self, price, qty=1):
        self.items.append((price, qty))

    def total(self, tax_rate=0.0):
        return calc_total_price(self.items, tax_rate)
PY
cat > "$W/shop/invoice.py" <<'PY'
import shop.pricing as pricing


def render(items, tax_rate):
    total = pricing.calc_total_price(items, tax_rate)
    return "TOTAL: %.2f (computed with calc_total_price)" % total
PY
cat > "$W/shop/report.py" <<'PY'
from shop import calc_total_price


def summary(orders):
    return {name: calc_total_price(items) for name, items in orders.items()}
PY
cat > "$W/shop/cli.py" <<'PY'
import sys

from .pricing import calc_total_price


def main(argv=None):
    argv = sys.argv[1:] if argv is None else argv
    items = [(float(a.split("x")[0]), int(a.split("x")[1])) for a in argv]
    print(calc_total_price(items))
PY
cat > "$W/README.md" <<'MD'
# shop

Use `calc_total_price(items, tax_rate)` to compute an order total.
`calc_total_price_cached` memoizes it by key.
MD
cat > "$W/docs/usage.md" <<'MD'
## Usage

```python
from shop import calc_total_price
print(calc_total_price([(9.99, 2)], 0.2))
```
MD
cat > "$W/tests/test_shop.py" <<'PY'
import os, sys, unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shop import calc_total_price, calc_total_price_cached
from shop.cart import Cart
from shop.invoice import render
from shop.report import summary


class T(unittest.TestCase):
    def test_total(self):
        self.assertEqual(calc_total_price([(10, 2), (5, 1)]), 25)
        self.assertEqual(calc_total_price([(10, 1)], 0.2), 12.0)

    def test_cached(self):
        self.assertEqual(calc_total_price_cached("k", [(1, 3)]), 3)

    def test_cart(self):
        c = Cart(); c.add(2.5, 2)
        self.assertEqual(c.total(), 5.0)

    def test_invoice(self):
        self.assertIn("TOTAL: 12.00", render([(10, 1)], 0.2))

    def test_report(self):
        self.assertEqual(summary({"a": [(1, 1)]}), {"a": 1})


if __name__ == "__main__":
    unittest.main()
PY
