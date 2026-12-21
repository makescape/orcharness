"""Value-added tax."""

from decimal import Decimal

from .config import CONFIG
from .money import round_money, to_decimal


class TaxCalculator:
    def rate_for(self, category):
        return CONFIG.tax_rate_for(category)

    def tax_for(self, amount, category):
        """Tax on ``amount`` for ``category``, rounded to the cent."""
        return round_money(to_decimal(amount) * self.rate_for(category))

    def _category(self, repo, sku):
        try:
            return repo.get_item(sku).category
        except KeyError:
            return "general"

    def order_tax(self, order, repo):
        """Tax of an order: computed line by line on the line totals.
        Discounts do not reduce the tax base."""
        total = Decimal("0")
        for line in order.lines:
            total += self.tax_for(line.total, self._category(repo, line.sku))
        return round_money(total)

    def breakdown(self, order, repo):
        """Tax per category, sorted by category name."""
        per_category = {}
        for line in order.lines:
            category = self._category(repo, line.sku)
            per_category[category] = per_category.get(category, Decimal("0")) + self.tax_for(line.total, category)
        return [(c, round_money(per_category[c])) for c in sorted(per_category)]
