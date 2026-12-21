import os
import sys
import unittest
from decimal import Decimal

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit import InvalidDiscount, InvalidOrder, InvalidQuantity, OutOfStock, Shop, UnknownItem  # noqa: E402


def make_shop():
    shop = Shop()
    shop.add_item("PEN", "Blue pen", "1.50", "office", 100)
    shop.add_item("BOOK", "Novel", "12.00", "books", 3)
    shop.add_item("TEA", "Green tea", "4.20", "food", 8)
    return shop


class ShopTest(unittest.TestCase):
    def test_order_totals(self):
        shop = make_shop()
        order = shop.create_order("ann")
        shop.add_line(order.id, "pen", 2)
        shop.add_line(order.id, "BOOK", 1)
        t = shop.totals(order.id)
        self.assertEqual(t.subtotal, Decimal("15.00"))
        self.assertEqual(t.tax, Decimal("1.26"))  # 0.60 on pens + 0.66 on the book
        self.assertEqual(t.total, Decimal("16.26"))

    def test_bulk_price(self):
        shop = make_shop()
        order = shop.create_order("bob")
        shop.add_line(order.id, "PEN", 6)
        shop.add_line(order.id, "PEN", 4)
        line = shop.order(order.id).lines[0]
        self.assertEqual((line.qty, line.unit_price), (10, Decimal("1.42")))

    def test_discount_capped(self):
        shop = make_shop()
        order = shop.create_order("cy")
        shop.add_line(order.id, "BOOK", 2)
        shop.apply_discount(order.id, "vip70")
        self.assertEqual(shop.totals(order.id).discount, Decimal("12.00"))

    def test_unknown_discount(self):
        shop = make_shop()
        order = shop.create_order("cy")
        with self.assertRaises(InvalidDiscount):
            shop.apply_discount(order.id, "NOPE")

    def test_checkout_takes_stock(self):
        shop = make_shop()
        order = shop.create_order("dee")
        shop.add_line(order.id, "TEA", 5)
        shop.checkout(order.id)
        self.assertEqual(shop.order(order.id).status, "paid")
        self.assertEqual(shop.inventory.stock_of("TEA"), 3)

    def test_checkout_is_atomic(self):
        shop = make_shop()
        order = shop.create_order("eve")
        shop.add_line(order.id, "TEA", 1)
        shop.add_line(order.id, "BOOK", 4)
        with self.assertRaises(OutOfStock):
            shop.checkout(order.id)
        self.assertEqual(shop.inventory.stock_of("TEA"), 8)
        self.assertEqual(shop.order(order.id).status, "draft")

    def test_cancel_paid_restores_stock(self):
        shop = make_shop()
        order = shop.create_order("fay")
        shop.add_line(order.id, "BOOK", 2)
        shop.checkout(order.id)
        shop.cancel(order.id)
        self.assertEqual(shop.inventory.stock_of("BOOK"), 3)
        with self.assertRaises(InvalidOrder):
            shop.cancel(order.id)

    def test_paid_order_is_frozen(self):
        shop = make_shop()
        order = shop.create_order("gus")
        shop.add_line(order.id, "PEN", 1)
        shop.checkout(order.id)
        with self.assertRaises(InvalidOrder):
            shop.add_line(order.id, "PEN", 1)

    def test_bad_quantity_and_unknown_item(self):
        shop = make_shop()
        order = shop.create_order("hal")
        with self.assertRaises(InvalidQuantity):
            shop.add_line(order.id, "PEN", 0)
        with self.assertRaises(UnknownItem):
            shop.add_line(order.id, "NOPE", 1)

    def test_low_stock(self):
        shop = make_shop()
        self.assertEqual([i.sku for i in shop.low_stock()], ["BOOK"])
        shop.restock("BOOK", 10)
        self.assertEqual(shop.low_stock(), [])


if __name__ == "__main__":
    unittest.main()
