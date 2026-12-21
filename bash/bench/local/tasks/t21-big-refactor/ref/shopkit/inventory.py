"""Stock management."""

from .errors import InvalidQuantity, OutOfStock, UnknownItem
from .models import Item


def _check_qty(qty):
    if isinstance(qty, bool) or not isinstance(qty, int) or qty <= 0:
        raise InvalidQuantity(qty)


class InventoryService:
    def __init__(self, repo, settings, audit):
        self.repo = repo
        self.settings = settings
        self.audit = audit

    def _item(self, sku):
        item = self.repo.find_item(sku)
        if item is None:
            raise UnknownItem(sku)
        return item

    def add_item(self, sku, name, price, category="general", stock=0):
        item = self.repo.add_item(Item(sku, name, price, category, stock))
        self.audit.record("item.added", item.sku, name=item.name, stock=item.stock)
        return item

    def stock_of(self, sku):
        return self._item(sku).stock

    def restock(self, sku, qty):
        _check_qty(qty)
        item = self._item(sku)
        item.stock += qty
        self.audit.record("stock.restocked", item.sku, qty=qty, stock=item.stock)
        return item.stock

    def check_available(self, sku, qty):
        item = self._item(sku)
        if item.stock < qty:
            raise OutOfStock(item.sku, qty, item.stock)
        return item

    def reserve(self, sku, qty):
        """Take ``qty`` units out of stock (used when an order is paid)."""
        _check_qty(qty)
        item = self.check_available(sku, qty)
        item.stock -= qty
        self.audit.record("stock.reserved", item.sku, qty=qty, stock=item.stock)
        return item.stock

    def release(self, sku, qty):
        """Put ``qty`` units back into stock (used when a paid order is cancelled)."""
        _check_qty(qty)
        item = self._item(sku)
        item.stock += qty
        self.audit.record("stock.released", item.sku, qty=qty, stock=item.stock)
        return item.stock

    def low_stock(self):
        """Items whose stock is at or below the low-stock threshold, by SKU."""
        limit = self.settings.low_stock_threshold
        return [item for item in self.repo.items() if item.stock <= limit]
