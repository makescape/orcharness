"""The ``Shop`` facade wires the repository and the services together."""

from .audit import AuditLog
from .config import Settings
from .discounts import DiscountService
from .inventory import InventoryService
from .orders import OrderService
from .pricing import PricingService
from .reports import ReportService
from .repository import InMemoryRepository
from .taxes import TaxCalculator


class Shop:
    def __init__(self, settings=None, audit=None):
        self.settings = settings if settings is not None else Settings()
        self.audit = audit if audit is not None else AuditLog()
        self.repo = InMemoryRepository()
        self.inventory = InventoryService(self.repo, self.settings, self.audit)
        self.pricing = PricingService(self.settings)
        self.taxes = TaxCalculator(self.settings)
        self.discounts = DiscountService(self.settings)
        self.orders = OrderService(self.repo, self.inventory, self.pricing, self.taxes, self.discounts, self.audit)
        self.reports = ReportService(self.repo, self.settings)

    @classmethod
    def from_catalog(cls, data, audit=None):
        """Build a shop from a catalog dict:
        ``{"settings": {...}, "items": [{"sku", "name", "price", ...}]}``."""
        shop = cls(Settings.from_dict(data.get("settings")), audit)
        for raw in data.get("items", []):
            shop.add_item(raw["sku"], raw["name"], str(raw["price"]),
                          raw.get("category", "general"), int(raw.get("stock", 0)))
        return shop

    # Catalog and stock.
    def add_item(self, sku, name, price, category="general", stock=0):
        return self.inventory.add_item(sku, name, price, category, stock)

    def find_item(self, sku, *, default=None):
        return self.repo.find_item(sku, default=default)

    def restock(self, sku, qty):
        return self.inventory.restock(sku, qty)

    def low_stock(self):
        return self.inventory.low_stock()

    # Orders.
    def create_order(self, customer):
        return self.orders.create(customer)

    def add_line(self, order_id, sku, qty):
        return self.orders.add_line(order_id, sku, qty)

    def remove_line(self, order_id, sku):
        return self.orders.remove_line(order_id, sku)

    def apply_discount(self, order_id, code):
        return self.orders.apply_discount(order_id, code)

    def totals(self, order_id):
        return self.orders.totals(order_id)

    def checkout(self, order_id):
        return self.orders.checkout(order_id)

    def cancel(self, order_id):
        return self.orders.cancel(order_id)

    def order(self, order_id):
        return self.repo.order_by_id(order_id)

    def format_money(self, amount):
        return self.pricing.format_price(amount)
