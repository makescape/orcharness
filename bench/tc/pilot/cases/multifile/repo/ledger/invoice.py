"""Invoice lines and totals."""
from ledger.money import to_amount


def line_total(quantity, unit_price):
    """Total of one line: quantity times the unit price (text)."""
    if quantity < 0:
        raise ValueError("negative quantity")
    return quantity * to_amount(unit_price)


def invoice_total(lines):
    """Sum of every (quantity, unit_price) line."""
    return sum(line_total(quantity, price) for quantity, price in lines)
