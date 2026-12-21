"""Shop configuration.

``CONFIG`` is the process-wide configuration object read by every service.
Change its attributes (or call ``CONFIG.load``) before using the shop, and
``CONFIG.reset()`` to go back to the defaults.
"""

from decimal import Decimal


class Config:
    def __init__(self):
        self.reset()

    def reset(self):
        self.currency = "EUR"
        self.default_tax_rate = Decimal("0.20")
        self.tax_rates = {"food": Decimal("0.055"), "books": Decimal("0.055")}
        self.low_stock_threshold = 5
        self.max_discount_pct = Decimal("50")
        self.bulk_threshold = 10
        self.bulk_discount_pct = Decimal("5")

    def tax_rate_for(self, category):
        """Tax rate for a product category, falling back to the default rate."""
        return self.tax_rates.get(category, self.default_tax_rate)

    def load(self, data):
        """Update the configuration from a plain dict (as found in a catalog
        file). Unknown keys are rejected so that typos do not go unnoticed."""
        data = dict(data or {})
        unknown = sorted(k for k in data if k not in vars(self))
        if unknown:
            raise ValueError("unknown setting(s): " + ", ".join(unknown))
        for key, value in data.items():
            if key == "tax_rates":
                value = {k: Decimal(str(v)) for k, v in value.items()}
            elif key in ("default_tax_rate", "max_discount_pct", "bulk_discount_pct"):
                value = Decimal(str(value))
            elif key in ("low_stock_threshold", "bulk_threshold"):
                value = int(value)
            setattr(self, key, value)


CONFIG = Config()
