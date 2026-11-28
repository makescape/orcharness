# shop

`shop.pricing.quote(lines)` prices an order. Amounts are integer cents.

- `lines` is a non-empty list of `(sku, quantity)` pairs: `sku` in `shop.catalog.PRODUCTS`, `quantity` an `int` ≥ 1
  (not a `bool`). Anything else raises `ValueError`.
- A line's price is unit price × quantity. `subtotal` is the sum of line prices.
- Tax is computed per line on its price, at the rate of the product's category (`shop.tax.RATES`), rounded half up
  to the cent; `tax` is the sum of the line taxes.
- Shipping is 490 cents, free when `subtotal` is at least 5000.
- `quote` returns a dict with `subtotal`, `tax`, `shipping` and `total` (`subtotal + tax + shipping`).
