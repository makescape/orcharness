"""Invoice totals, in cents."""


def invoice_total(lines):
    hundredths = sum(quantity * price * (100 + percent) for quantity, price, percent in lines)
    return -(-hundredths // 100)
