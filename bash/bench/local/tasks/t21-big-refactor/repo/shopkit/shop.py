"""The ``Shop`` facade wires the repository and the services together."""

from .config import CONFIG
from .discounts import DiscountService
from .inventory import InventoryService
from .orders import OrderService
from .pricing import PricingService
from .reports import ReportService
from .repository import InMemoryRepository
from .taxes import TaxCalculator


class Shop:
    def __init__(self):
        self.repo = InMemoryRepository()
        self.inventory = InventoryService(self.repo)
        self.pricing = PricingService()
        self.taxes = TaxCalculator()
        self.discounts = DiscountService()
        self.orders = OrderService(self.repo, self.inventory, self.pricing, self.taxes, self.discounts)
        self.reports = ReportService(self.repo)

    @classmethod
    def from_catalog(cls, data):
        """Build a shop from a catalog dict:
        ``{"settings": {...}, "items": [{"sku", "name", "price", ...}]}``.
        The settings are loaded into ``CONFIG``."""
        CONFIG.load(data.get("settings"))
        shop = cls()
        for raw in data.get("items", []):
            shop.add_item(raw["sku"], raw["name"], str(raw["price"]),
                          raw.get("category", "general"), int(raw.get("stock", 0)))
        return shop

    # Catalog and stock.
    def add_item(self, sku, name, price, category="general", stock=0):
        return self.inventory.add_item(sku, name, price, category, stock)

    def get_item(self, sku):
        return self.repo.get_item(sku)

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
