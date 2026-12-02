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

    def get_item(self, sku):
        """Return the item for ``sku`` (normalized). Raises ``KeyError`` when
        the SKU is unknown."""
        return self._items[normalize_sku(sku)]

    def has_item(self, sku):
        try:
            self.get_item(sku)
        except (KeyError, ValueError):
            return False
        return True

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
