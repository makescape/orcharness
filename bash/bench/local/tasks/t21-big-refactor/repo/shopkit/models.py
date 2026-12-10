"""Plain data objects."""

from dataclasses import dataclass, field
from decimal import Decimal

from .money import round_money, to_decimal

ORDER_STATUSES = ("draft", "paid", "cancelled")


def normalize_sku(sku):
    """SKUs are case-insensitive and surrounding blanks are ignored."""
    if not isinstance(sku, str) or not sku.strip():
        raise ValueError("invalid sku: %r" % (sku,))
    return sku.strip().upper()


@dataclass
class Item:
    sku: str
    name: str
    price: Decimal
    category: str = "general"
    stock: int = 0

    def __post_init__(self):
        self.sku = normalize_sku(self.sku)
        self.price = to_decimal(self.price)
        if self.price < 0:
            raise ValueError("price must not be negative")
        if self.stock < 0:
            raise ValueError("stock must not be negative")


@dataclass
class OrderLine:
    sku: str
    qty: int
    unit_price: Decimal

    @property
    def total(self):
        return round_money(self.unit_price * self.qty)


@dataclass
class Order:
    id: str
    customer: str
    lines: list = field(default_factory=list)
    status: str = "draft"
    discount_code: str = None

    def line_for(self, sku):
        sku = normalize_sku(sku)
        for line in self.lines:
            if line.sku == sku:
                return line
        return None

    @property
    def item_count(self):
        return sum(line.qty for line in self.lines)


@dataclass
class Totals:
    subtotal: Decimal
    discount: Decimal
    tax: Decimal
    total: Decimal
