"""Invoice totals, in cents."""


def invoice_total(lines):
    total = 0
    for quantity, price, percent in lines:
        net = quantity * price
        total += net + (net * percent + 50) // 100
    return total
