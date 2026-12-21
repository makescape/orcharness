"""Exceptions raised by shopkit."""


class ShopError(Exception):
    """Base class of every shopkit error."""


class UnknownItem(ShopError):
    def __init__(self, sku):
        super().__init__("unknown item: %s" % sku)
        self.sku = sku


class DuplicateItem(ShopError):
    def __init__(self, sku):
        super().__init__("item already exists: %s" % sku)
        self.sku = sku


class InvalidQuantity(ShopError):
    def __init__(self, qty):
        super().__init__("quantity must be a positive integer, got %r" % (qty,))
        self.qty = qty


class OutOfStock(ShopError):
    def __init__(self, sku, requested, available):
        super().__init__("not enough stock for %s: requested %d, available %d" % (sku, requested, available))
        self.sku = sku
        self.requested = requested
        self.available = available


class InvalidOrder(ShopError):
    pass


class InvalidDiscount(ShopError):
    pass
