import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(__file__), ".."))
from shopkit.errors import DuplicateItem, InvalidOrder  # noqa: E402
from shopkit.models import Item, Order  # noqa: E402
from shopkit.repository import InMemoryRepository  # noqa: E402


class RepositoryTest(unittest.TestCase):
    def setUp(self):
        self.repo = InMemoryRepository()
        self.repo.add_item(Item("B2", "Bolt", "0.10", "hardware", 50))
        self.repo.add_item(Item("A1", "Anchor", "0.30", "hardware", 20))

    def test_get_item_normalizes(self):
        self.assertEqual(self.repo.get_item(" a1 ").name, "Anchor")

    def test_get_item_unknown(self):
        with self.assertRaises(KeyError):
            self.repo.get_item("ZZ")

    def test_duplicate_rejected(self):
        with self.assertRaises(DuplicateItem):
            self.repo.add_item(Item("a1", "Again", "1"))

    def test_items_sorted(self):
        self.assertEqual([i.sku for i in self.repo.items()], ["A1", "B2"])

    def test_order_ids(self):
        self.assertEqual(self.repo.next_order_id(), "O0001")
        self.assertEqual(self.repo.next_order_id(), "O0002")

    def test_orders(self):
        self.repo.save_order(Order("O0001", "ann"))
        self.repo.save_order(Order("O0002", "bob", status="paid"))
        self.assertEqual([o.id for o in self.repo.orders(status="paid")], ["O0002"])
        with self.assertRaises(InvalidOrder):
            self.repo.order_by_id("O0009")


if __name__ == "__main__":
    unittest.main()
