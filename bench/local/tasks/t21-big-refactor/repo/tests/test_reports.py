import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit import Shop  # noqa: E402


def sold_shop():
    shop = Shop()
    shop.add_item("PEN", "Blue pen", "1.50", "office", 100)
    shop.add_item("BOOK", "Novel", "12.00", "books", 3)
    shop.add_item("TEA", "Green tea", "4.20", "food", 8)
    a = shop.create_order("ann")
    shop.add_line(a.id, "PEN", 3)
    shop.add_line(a.id, "TEA", 2)
    shop.checkout(a.id)
    b = shop.create_order("bob")
    shop.add_line(b.id, "TEA", 1)
    shop.checkout(b.id)
    c = shop.create_order("cy")
    shop.add_line(c.id, "BOOK", 1)  # never paid
    return shop


class ReportsTest(unittest.TestCase):
    def test_sales_by_category(self):
        rows = sold_shop().reports.sales_by_category()
        self.assertEqual(rows, [
            {"category": "food", "quantity": 3, "revenue": Decimal("12.60")},
            {"category": "office", "quantity": 3, "revenue": Decimal("4.50")},
        ])

    def test_stock_report_status(self):
        rows = sold_shop().reports.stock_report()
        self.assertEqual([(r["sku"], r["stock"], r["status"]) for r in rows],
                         [("BOOK", 3, "low"), ("PEN", 97, "ok"), ("TEA", 5, "low")])
        self.assertEqual(rows[1]["value"], Decimal("145.50"))

    def test_sales_text(self):
        self.assertEqual(sold_shop().reports.sales_text(),
                         "category  quantity  revenue\n"
                         "food      3         12.60\n"
                         "office    3         4.50\n")

    def test_top_items(self):
        self.assertEqual(sold_shop().reports.top_items(2), [("PEN", 3), ("TEA", 3)])


if __name__ == "__main__":
    unittest.main()
