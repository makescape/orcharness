"""Unit prices and order subtotals."""

from .money import percent_of, round_money, sum_money


class PricingService:
    def __init__(self, settings):
        self.settings = settings

    def unit_price(self, item, qty):
        """Catalog price, minus the bulk discount when ``qty`` reaches the
        bulk threshold."""
        price = round_money(item.price)
        if qty >= self.settings.bulk_threshold:
            price -= percent_of(price, self.settings.bulk_discount_pct)
        return price

    def subtotal(self, order):
        return sum_money(line.total for line in order.lines)

    def format_price(self, amount):
        return "%s %s" % (round_money(amount), self.settings.currency)
