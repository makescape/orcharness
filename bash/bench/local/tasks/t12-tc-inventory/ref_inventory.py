"""Implement the contract in README.md using only the standard library."""


def _is_int(value):
    return isinstance(value, int) and not isinstance(value, bool)


def _is_id(value):
    return isinstance(value, str) and value != ""


def _validate_quantities(mapping, name):
    if not isinstance(mapping, dict):
        raise ValueError(f"{name} must be a dict")
    for key, value in mapping.items():
        if not _is_id(key):
            raise ValueError(f"{name} ids must be non-empty strings")
        if not _is_int(value) or value < 0:
            raise ValueError(f"{name} values must be non-negative integers")


def apply_batch(stock, operations):
    _validate_quantities(stock, "stock")
    if not isinstance(operations, list):
        raise ValueError("operations must be a list")
    for op in operations:
        if not isinstance(op, dict) or set(op.keys()) != {"product", "delta"}:
            raise ValueError("operation must have exactly 'product' and 'delta'")
        if not _is_id(op["product"]):
            raise ValueError("product must be a non-empty string")
        if not _is_int(op["delta"]):
            raise ValueError("delta must be an integer")

    result = dict(stock)
    for op in operations:
        product = op["product"]
        quantity = result.get(product, 0) + op["delta"]
        if quantity < 0:
            raise ValueError(f"insufficient stock for {product!r}")
        result[product] = quantity
    return result


def summarize(stock, prices):
    _validate_quantities(stock, "stock")
    _validate_quantities(prices, "prices")
    units = 0
    value_cents = 0
    products = 0
    for product, quantity in stock.items():
        if product not in prices:
            raise ValueError(f"missing price for {product!r}")
        units += quantity
        value_cents += quantity * prices[product]
        if quantity > 0:
            products += 1
    return {"units": units, "valueCents": value_cents, "products": products}
