"""Discount codes."""

from decimal import Decimal

from .errors import InvalidDiscount
from .money import percent_of, round_money

DEFAULT_CODES = {
    "WELCOME10": ("percent", Decimal("10")),
    "HALF": ("percent", Decimal("50")),
    "VIP70": ("percent", Decimal("70")),
    "FIVEOFF": ("fixed", Decimal("5")),
}


class DiscountService:
    def __init__(self, settings, codes=None):
        self.settings = settings
        self.codes = dict(DEFAULT_CODES if codes is None else codes)

    def normalize(self, code):
        code = (code or "").strip().upper()
        if code not in self.codes:
            raise InvalidDiscount("unknown discount code: %r" % code)
        return code

    def amount(self, code, subtotal):
        """Discount granted by ``code`` on ``subtotal``. Percentages are capped
        by ``max_discount_pct``; a fixed discount never exceeds the subtotal."""
        if code is None:
            return Decimal("0.00")
        kind, value = self.codes[self.normalize(code)]
        if kind == "percent":
            pct = min(value, self.settings.max_discount_pct)
            return percent_of(subtotal, pct)
        return round_money(min(value, subtotal))
