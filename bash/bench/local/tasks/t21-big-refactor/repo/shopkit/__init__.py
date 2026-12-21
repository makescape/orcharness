"""shopkit: a small in-memory shop (catalog, stock, orders, reports)."""

from .config import CONFIG
from .errors import (
    DuplicateItem,
    InvalidDiscount,
    InvalidOrder,
    InvalidQuantity,
    OutOfStock,
    ShopError,
    UnknownItem,
)
from .shop import Shop

__all__ = [
    "CONFIG", "DuplicateItem", "InvalidDiscount", "InvalidOrder",
    "InvalidQuantity", "OutOfStock", "Shop", "ShopError", "UnknownItem",
]
