"""In-memory storage for items and orders."""

from .errors import DuplicateItem, InvalidOrder
from .models import normalize_sku


class InMemoryRepository:
    def __init__(self):
        self._items = {}
        self._orders = {}
        self._next_order = 1

    # -- items -------------------------------------------------------------

    def add_item(self, item):
        if item.sku in self._items:
            raise DuplicateItem(item.sku)
        self._items[item.sku] = item
        return item

    def find_item(self, sku, *, default=None):
        """Return the item for ``sku`` (normalized), or ``default`` when the
        SKU is unknown. Never raises ``KeyError``."""
        try:
            key = normalize_sku(sku)
        except ValueError:
            return default
        return self._items.get(key, default)

    def has_item(self, sku):
        return self.find_item(sku) is not None

    def items(self):
        """All items sorted by SKU."""
        return [self._items[k] for k in sorted(self._items)]

    # -- orders ------------------------------------------------------------

    def next_order_id(self):
        order_id = "O%04d" % self._next_order
        self._next_order += 1
        return order_id

    def save_order(self, order):
        self._orders[order.id] = order
        return order

    def order_by_id(self, order_id):
        order = self._orders.get(order_id)
        if order is None:
            raise InvalidOrder("unknown order: %s" % order_id)
        return order

    def orders(self, status=None):
        """Orders in creation order, optionally filtered by status."""
        return [o for o in self._orders.values() if status is None or o.status == status]
