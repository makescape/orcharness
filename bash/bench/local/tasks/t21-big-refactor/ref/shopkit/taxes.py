"""Value-added tax."""

from decimal import Decimal

from .money import round_money, to_decimal


class TaxCalculator:
    def __init__(self, settings):
        self.settings = settings

    def rate_for(self, category):
        return self.settings.tax_rate_for(category)

    def tax_for(self, amount, category):
        """Tax on ``amount`` for ``category``, rounded to the cent."""
        return round_money(to_decimal(amount) * self.rate_for(category))

    def order_tax(self, order, repo):
        """Tax of an order: computed line by line on the line totals.
        Discounts do not reduce the tax base."""
        total = Decimal("0")
        for line in order.lines:
            item = repo.find_item(line.sku)
            category = item.category if item is not None else "general"
            total += self.tax_for(line.total, category)
        return round_money(total)

    def breakdown(self, order, repo):
        """Tax per category, sorted by category name."""
        per_category = {}
        for line in order.lines:
            item = repo.find_item(line.sku)
            category = item.category if item is not None else "general"
            per_category[category] = per_category.get(category, Decimal("0")) + self.tax_for(line.total, category)
        return [(c, round_money(per_category[c])) for c in sorted(per_category)]
