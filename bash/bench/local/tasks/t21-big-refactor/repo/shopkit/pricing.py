"""Unit prices and order subtotals."""

from .config import CONFIG
from .money import percent_of, round_money, sum_money


class PricingService:
    def unit_price(self, item, qty):
        """Catalog price, minus the bulk discount when ``qty`` reaches the
        bulk threshold."""
        price = round_money(item.price)
        if qty >= CONFIG.bulk_threshold:
            price -= percent_of(price, CONFIG.bulk_discount_pct)
        return price

    def subtotal(self, order):
        return sum_money(line.total for line in order.lines)

    def format_price(self, amount):
        return "%s %s" % (round_money(amount), CONFIG.currency)
