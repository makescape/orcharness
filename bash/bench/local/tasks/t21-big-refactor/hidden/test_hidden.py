"""Hidden acceptance tests for t21-big-refactor. Run with WORKDIR=<copy of the workdir>."""

import ast
import dataclasses
import importlib
import io
import json
import os
import pkgutil
import shutil
import sys
import tempfile
import unittest
from decimal import Decimal

W = os.environ["WORKDIR"]
sys.path.insert(0, W)

import shopkit  # noqa: E402
from shopkit import Shop  # noqa: E402
from shopkit.audit import AuditEntry, AuditLog  # noqa: E402
from shopkit.cli import main as cli_main  # noqa: E402
from shopkit.config import Settings  # noqa: E402
from shopkit.inventory import InventoryService  # noqa: E402
from shopkit.reports import to_csv  # noqa: E402
from shopkit.repository import InMemoryRepository  # noqa: E402
from shopkit.taxes import TaxCalculator  # noqa: E402


def py_files(*dirs):
    for d in dirs:
        for root, _, files in os.walk(os.path.join(W, d)):
            for f in sorted(files):
                if f.endswith(".py"):
                    yield os.path.join(root, f)


def names_in(path):
    with open(path, encoding="utf-8") as f:
        tree = ast.parse(f.read(), path)
    for node in ast.walk(tree):
        if isinstance(node, ast.Name):
            yield node.id, node
        elif isinstance(node, ast.Attribute):
            yield node.attr, node
        elif isinstance(node, ast.alias):
            yield node.name.split(".")[-1], node
            if node.asname:
                yield node.asname, node
        elif isinstance(node, (ast.FunctionDef, ast.ClassDef)):
            yield node.name, node
        elif isinstance(node, ast.Global):
            yield "<global>", node


def shop_with_items(settings=None, audit=None):
    shop = Shop(settings, audit) if audit is not None else Shop(settings)
    shop.add_item("PEN", "Blue pen", "1.50", "office", 100)
    shop.add_item("BOOK", "Novel", "12.00", "books", 3)
    shop.add_item("TEA", "Green tea", "4.20", "food", 8)
    return shop


class NoGlobalConfig(unittest.TestCase):
    def test_config_module_has_no_CONFIG(self):
        import shopkit.config as config
        self.assertFalse(hasattr(config, "CONFIG"))

    def test_no_CONFIG_name_and_no_global_statement(self):
        for path in py_files("shopkit", "tests"):
            for name, node in names_in(path):
                self.assertNotEqual(name, "CONFIG", "%s:%d" % (path, getattr(node, "lineno", 0)))
                self.assertNotEqual(name, "<global>", "%s:%d" % (path, getattr(node, "lineno", 0)))

    def test_no_module_level_settings_instance(self):
        for mod in pkgutil.iter_modules(shopkit.__path__):
            if mod.name == "__main__":
                continue
            m = importlib.import_module("shopkit." + mod.name)
            for name, value in vars(m).items():
                self.assertNotIsInstance(value, Settings, "shopkit.%s.%s" % (mod.name, name))

    def test_settings_frozen(self):
        with self.assertRaises(dataclasses.FrozenInstanceError):
            Settings().currency = "USD"

    def test_shop_keeps_given_settings(self):
        s = Settings(currency="CHF")
        shop = Shop(s)
        self.assertIs(shop.settings, s)
        self.assertIsInstance(Shop().settings, Settings)
        self.assertIs(Shop(settings=s).settings, s)

    def test_two_shops_are_independent(self):
        a = shop_with_items(Settings(currency="USD", default_tax_rate=Decimal("0.10")))
        b = shop_with_items()
        for shop in (a, b):
            o = shop.create_order("ann")
            shop.add_line(o.id, "PEN", 2)
        self.assertEqual(a.totals("O0001").tax, Decimal("0.30"))
        self.assertEqual(b.totals("O0001").tax, Decimal("0.60"))
        self.assertEqual(a.format_money(Decimal("1")), "1.00 USD")
        self.assertEqual(b.format_money(Decimal("1")), "1.00 EUR")

    def test_low_stock_threshold_per_shop(self):
        a = shop_with_items(Settings(low_stock_threshold=8))
        b = shop_with_items(Settings(low_stock_threshold=2))
        self.assertEqual([i.sku for i in a.low_stock()], ["BOOK", "TEA"])
        self.assertEqual(b.low_stock(), [])

    def test_bulk_and_discount_settings_per_shop(self):
        shop = shop_with_items(Settings(bulk_threshold=2, bulk_discount_pct=Decimal("10"), max_discount_pct=Decimal("30")))
        o = shop.create_order("ann")
        shop.add_line(o.id, "BOOK", 2)
        shop.apply_discount(o.id, "VIP70")
        t = shop.totals(o.id)
        self.assertEqual(t.subtotal, Decimal("21.60"))
        self.assertEqual(t.discount, Decimal("6.48"))

    def test_catalog_does_not_leak(self):
        Shop.from_catalog({"settings": {"currency": "USD"}, "items": []})
        self.assertEqual(Shop().settings.currency, "EUR")
        self.assertEqual(Shop().format_money(Decimal("2")), "2.00 EUR")

    def test_services_take_settings(self):
        taxes = TaxCalculator(Settings(tax_rates={"toys": Decimal("0.07")}))
        self.assertEqual(taxes.tax_for(Decimal("100"), "toys"), Decimal("7.00"))
        self.assertEqual(taxes.tax_for(Decimal("100"), "food"), Decimal("20.00"))
        repo = InMemoryRepository()
        inv = InventoryService(repo, Settings(low_stock_threshold=0), AuditLog())
        inv.add_item("A", "a", "1", stock=1)
        self.assertEqual(inv.low_stock(), [])


class FindItem(unittest.TestCase):
    def test_no_get_item_left(self):
        for path in py_files("shopkit", "tests"):
            for name, node in names_in(path):
                self.assertNotEqual(name, "get_item", "%s:%d" % (path, getattr(node, "lineno", 0)))

    def test_repo_find_item(self):
        shop = shop_with_items()
        self.assertEqual(shop.repo.find_item(" pen ").name, "Blue pen")
        self.assertIsNone(shop.repo.find_item("NOPE"))
        marker = object()
        self.assertIs(shop.repo.find_item("NOPE", default=marker), marker)
        self.assertEqual(shop.repo.find_item("tea", default=marker).sku, "TEA")

    def test_default_is_keyword_only(self):
        shop = shop_with_items()
        with self.assertRaises(TypeError):
            shop.repo.find_item("NOPE", 5)
        with self.assertRaises(TypeError):
            shop.find_item("NOPE", 5)

    def test_shop_find_item(self):
        shop = shop_with_items()
        self.assertEqual(shop.find_item("book").sku, "BOOK")
        self.assertIsNone(shop.find_item("zz"))
        self.assertEqual(shop.find_item("zz", default="none"), "none")

    def test_blank_sku_returns_default(self):
        shop = shop_with_items()
        self.assertIsNone(shop.find_item("   "))
        self.assertEqual(shop.find_item("", default=0), 0)


class Audit(unittest.TestCase):
    def test_entry_shape(self):
        self.assertTrue(dataclasses.is_dataclass(AuditEntry))
        self.assertEqual([f.name for f in dataclasses.fields(AuditEntry)], ["seq", "action", "target", "details"])
        e = AuditLog().record("x.y", "T", a=1)
        with self.assertRaises(dataclasses.FrozenInstanceError):
            e.seq = 3
        self.assertEqual((e.seq, e.action, e.target, e.details), (1, "x.y", "T", {"a": 1}))

    def test_shop_uses_given_log(self):
        log = AuditLog()
        shop = Shop(audit=log)
        self.assertIs(shop.audit, log)
        self.assertIsInstance(Shop().audit, AuditLog)
        shop.add_item("a1", "Anchor", "0.30", "hardware", 20)
        self.assertEqual(log.entries, [AuditEntry(1, "item.added", "A1", {"name": "Anchor", "stock": 20})])

    def test_full_flow(self):
        shop = shop_with_items()
        start = len(shop.audit.entries)
        self.assertEqual(start, 3)
        o = shop.create_order(" ann ")
        shop.add_line(o.id, "pen", 2)
        shop.add_line(o.id, "TEA", 1)
        shop.add_line(o.id, "PEN", 1)
        shop.remove_line(o.id, "tea")
        shop.add_line(o.id, "BOOK", 1)
        shop.apply_discount(o.id, "welcome10")
        shop.checkout(o.id)
        shop.restock("BOOK", 4)
        shop.cancel(o.id)
        got = [(e.seq, e.action, e.target, e.details) for e in shop.audit.entries[start:]]
        self.assertEqual(got, [
            (4, "order.created", "O0001", {"customer": "ann"}),
            (5, "order.line_added", "O0001", {"sku": "PEN", "qty": 2}),
            (6, "order.line_added", "O0001", {"sku": "TEA", "qty": 1}),
            (7, "order.line_added", "O0001", {"sku": "PEN", "qty": 1}),
            (8, "order.line_removed", "O0001", {"sku": "TEA"}),
            (9, "order.line_added", "O0001", {"sku": "BOOK", "qty": 1}),
            (10, "order.discount_applied", "O0001", {"code": "WELCOME10"}),
            (11, "stock.reserved", "PEN", {"qty": 3, "stock": 97}),
            (12, "stock.reserved", "BOOK", {"qty": 1, "stock": 2}),
            (13, "order.paid", "O0001", {"total": "16.41"}),
            (14, "stock.restocked", "BOOK", {"qty": 4, "stock": 6}),
            (15, "stock.released", "PEN", {"qty": 3, "stock": 100}),
            (16, "stock.released", "BOOK", {"qty": 1, "stock": 7}),
            (17, "order.cancelled", "O0001", {"refunded": True}),
        ])

    def test_cancel_draft(self):
        shop = shop_with_items()
        o = shop.create_order("bob")
        shop.cancel(o.id)
        self.assertEqual(shop.audit.entries[-1].details, {"refunded": False})
        self.assertEqual(shop.audit.actions()[-2:], ["order.created", "order.cancelled"])

    def test_failures_record_nothing(self):
        shop = shop_with_items()
        o = shop.create_order("eve")
        shop.add_line(o.id, "TEA", 1)
        shop.add_line(o.id, "BOOK", 4)
        n = len(shop.audit.entries)
        for call in (lambda: shop.checkout(o.id), lambda: shop.add_line(o.id, "NOPE", 1),
                     lambda: shop.add_line(o.id, "PEN", 0), lambda: shop.apply_discount(o.id, "BAD"),
                     lambda: shop.restock("NOPE", 1), lambda: shop.remove_line(o.id, "PEN"),
                     lambda: shop.add_item("pen", "dup", "1")):
            with self.assertRaises(shopkit.ShopError):
                call()
        self.assertEqual(len(shop.audit.entries), n)
        self.assertEqual(shop.inventory.stock_of("TEA"), 8)

    def test_reads_record_nothing(self):
        shop = shop_with_items()
        o = shop.create_order("ann")
        shop.add_line(o.id, "PEN", 1)
        n = len(shop.audit.entries)
        shop.totals(o.id)
        shop.find_item("PEN")
        shop.low_stock()
        shop.reports.stock_report()
        shop.reports.sales_csv()
        shop.order(o.id)
        self.assertEqual(len(shop.audit.entries), n)

    def test_direct_inventory_service_records(self):
        log = AuditLog()
        inv = InventoryService(InMemoryRepository(), Settings(), log)
        inv.add_item("x", "X", "2.00", stock=1)
        inv.restock("X", 2)
        inv.reserve("X", 3)
        inv.release("X", 1)
        self.assertEqual([(e.action, e.details) for e in log.entries], [
            ("item.added", {"name": "X", "stock": 1}),
            ("stock.restocked", {"qty": 2, "stock": 3}),
            ("stock.reserved", {"qty": 3, "stock": 0}),
            ("stock.released", {"qty": 1, "stock": 1}),
        ])


class Csv(unittest.TestCase):
    def test_basic(self):
        rows = [{"a": "x", "b": 1}, {"a": "y", "b": Decimal("2.5")}]
        self.assertEqual(to_csv(rows, ["a", "b"]), "a,b\r\nx,1\r\ny,2.50\r\n")

    def test_header_only(self):
        self.assertEqual(to_csv([], ["sku", "name"]), "sku,name\r\n")

    def test_escaping(self):
        rows = [
            {"v": 'say "hi"'}, {"v": "a,b"}, {"v": "two\nlines"}, {"v": "cr\rhere"},
            {"v": " lead"}, {"v": "trail "}, {"v": ""}, {"v": None}, {"v": "in side"}, {"v": "x;y"},
        ]
        self.assertEqual(to_csv(rows, ["v"]),
                         'v\r\n"say ""hi"""\r\n"a,b"\r\n"two\nlines"\r\n"cr\rhere"\r\n'
                         '" lead"\r\n"trail "\r\n\r\n\r\nin side\r\nx;y\r\n')

    def test_empty_fields_not_quoted(self):
        self.assertEqual(to_csv([{"a": "", "b": None, "c": "z"}], ["a", "b", "c"]), "a,b,c\r\n,,z\r\n")

    def test_missing_key_is_empty(self):
        self.assertEqual(to_csv([{"a": 1}], ["a", "b"]), "a,b\r\n1,\r\n")

    def test_semicolon_delimiter(self):
        rows = [{"a": "1,5", "b": "x;y"}]
        self.assertEqual(to_csv(rows, ["a", "b"], delimiter=";"), 'a;b\r\n1,5;"x;y"\r\n')

    def test_header_is_escaped(self):
        self.assertEqual(to_csv([], ["a b", "c,d"]), 'a b,"c,d"\r\n')

    def test_sales_csv(self):
        shop = shop_with_items()
        o = shop.create_order("ann")
        shop.add_line(o.id, "PEN", 3)
        shop.add_line(o.id, "TEA", 2)
        shop.checkout(o.id)
        self.assertEqual(shop.reports.sales_csv(), "category,quantity,revenue\r\nfood,2,8.40\r\noffice,3,4.50\r\n")

    def test_stock_csv(self):
        shop = Shop()
        shop.add_item("Q1", 'Mug "XL", blue', "3.10", "kitchen", 2)
        shop.add_item("Q2", "Plate", "1.05", "kitchen", 30)
        self.assertEqual(shop.reports.stock_csv(),
                         "sku,name,category,stock,value,status\r\n"
                         'Q1,"Mug ""XL"", blue",kitchen,2,6.20,low\r\n'
                         "Q2,Plate,kitchen,30,31.50,ok\r\n")

    def test_cli_csv(self):
        d = tempfile.mkdtemp()
        try:
            path = os.path.join(d, "c.json")
            with open(path, "w") as f:
                json.dump({"settings": {"low_stock_threshold": 1}, "items": [
                    {"sku": "A", "name": "Ink, black", "price": "2", "category": "office", "stock": 1},
                    {"sku": "B", "name": "Pad", "price": "0.5", "category": "office", "stock": 4}]}, f)
            out = io.StringIO()
            self.assertEqual(cli_main(["--catalog", path, "report", "stock", "--csv"], out=out), 0)
            self.assertEqual(out.getvalue(), 'sku,name,category,stock,value,status\r\nA,"Ink, black",office,1,2.00,low\r\n'
                                             "B,Pad,office,4,2.00,ok\r\n")
            out = io.StringIO()
            self.assertEqual(cli_main(["--catalog", path, "item", "zz"], out=out), 1)
            self.assertEqual(out.getvalue(), "unknown item: ZZ\n")
            self.assertEqual(Shop().settings.low_stock_threshold, 5)
        finally:
            shutil.rmtree(d)


if __name__ == "__main__":
    unittest.main()
