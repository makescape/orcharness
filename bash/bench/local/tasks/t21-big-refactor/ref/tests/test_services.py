import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit.audit import AuditLog  # noqa: E402
from shopkit.config import Settings  # noqa: E402
from shopkit.discounts import DiscountService  # noqa: E402
from shopkit.errors import UnknownItem  # noqa: E402
from shopkit.inventory import InventoryService  # noqa: E402
from shopkit.models import Item  # noqa: E402
from shopkit.pricing import PricingService  # noqa: E402
from shopkit.repository import InMemoryRepository  # noqa: E402
from shopkit.taxes import TaxCalculator  # noqa: E402


class ServicesTest(unittest.TestCase):
    def test_tax_rates(self):
        taxes = TaxCalculator(Settings())
        self.assertEqual(taxes.tax_for(Decimal("10.00"), "food"), Decimal("0.55"))
        self.assertEqual(taxes.tax_for(Decimal("10.00"), "toys"), Decimal("2.00"))

    def test_custom_default_rate(self):
        taxes = TaxCalculator(Settings(default_tax_rate=Decimal("0.10")))
        self.assertEqual(taxes.tax_for(Decimal("10.00"), "toys"), Decimal("1.00"))

    def test_fixed_discount_never_exceeds_subtotal(self):
        self.assertEqual(DiscountService(Settings()).amount("FIVEOFF", Decimal("3.20")), Decimal("3.20"))

    def test_max_discount_setting(self):
        discounts = DiscountService(Settings(max_discount_pct=Decimal("20")))
        self.assertEqual(discounts.amount("HALF", Decimal("10.00")), Decimal("2.00"))

    def test_bulk_threshold_setting(self):
        pricing = PricingService(Settings(bulk_threshold=3))
        self.assertEqual(pricing.unit_price(Item("A", "a", "2.00"), 3), Decimal("1.90"))

    def test_inventory_unknown(self):
        inv = InventoryService(InMemoryRepository(), Settings(), AuditLog())
        with self.assertRaises(UnknownItem):
            inv.restock("NOPE", 1)


if __name__ == "__main__":
    unittest.main()
