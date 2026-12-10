"""Shop settings.

A ``Settings`` value is built once by the caller and passed explicitly to
``Shop`` and to every service that needs it. Settings are immutable: use
``with_changes`` to derive a variant.
"""

from dataclasses import dataclass, field, replace
from decimal import Decimal


def _default_tax_rates():
    return {"food": Decimal("0.055"), "books": Decimal("0.055")}


@dataclass(frozen=True)
class Settings:
    currency: str = "EUR"
    default_tax_rate: Decimal = Decimal("0.20")
    tax_rates: dict = field(default_factory=_default_tax_rates)
    low_stock_threshold: int = 5
    max_discount_pct: Decimal = Decimal("50")
    bulk_threshold: int = 10
    bulk_discount_pct: Decimal = Decimal("5")

    def tax_rate_for(self, category):
        """Tax rate for a product category, falling back to the default rate."""
        return self.tax_rates.get(category, self.default_tax_rate)

    def with_changes(self, **changes):
        return replace(self, **changes)

    @classmethod
    def from_dict(cls, data):
        """Build settings from a plain dict (as found in a catalog file).

        Unknown keys are rejected so that typos do not go unnoticed.
        """
        data = dict(data or {})
        known = set(cls.__dataclass_fields__)
        unknown = sorted(set(data) - known)
        if unknown:
            raise ValueError("unknown setting(s): " + ", ".join(unknown))
        kwargs = {}
        for key, value in data.items():
            if key == "tax_rates":
                kwargs[key] = {k: Decimal(str(v)) for k, v in value.items()}
            elif key in ("default_tax_rate", "max_discount_pct", "bulk_discount_pct"):
                kwargs[key] = Decimal(str(value))
            elif key in ("low_stock_threshold", "bulk_threshold"):
                kwargs[key] = int(value)
            else:
                kwargs[key] = value
        return cls(**kwargs)
