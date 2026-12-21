"""Command line: ``python3 -m shopkit --catalog FILE COMMAND ...``.

Commands:
  item SKU                      show one item
  stock [--low]                 list items (only low-stock ones with --low)
  report sales|stock [--csv]    print a report as a text table or as CSV
  order CUSTOMER SKU:QTY... [--code CODE]
                                create and pay an order, print its totals
"""

import argparse
import json
import sys

from .errors import ShopError
from .shop import Shop


def _parser():
    p = argparse.ArgumentParser(prog="shopkit")
    p.add_argument("--catalog", required=True)
    sub = p.add_subparsers(dest="command", required=True)
    item = sub.add_parser("item")
    item.add_argument("sku")
    stock = sub.add_parser("stock")
    stock.add_argument("--low", action="store_true")
    report = sub.add_parser("report")
    report.add_argument("kind", choices=("sales", "stock"))
    report.add_argument("--csv", action="store_true")
    order = sub.add_parser("order")
    order.add_argument("customer")
    order.add_argument("lines", nargs="+")
    order.add_argument("--code")
    return p


def _load(path):
    with open(path, encoding="utf-8") as f:
        data = json.load(f)
    shop = Shop.from_catalog(data)
    for raw in data.get("orders", []):
        order = shop.create_order(raw["customer"])
        for sku, qty in raw["lines"]:
            shop.add_line(order.id, sku, int(qty))
        if raw.get("code"):
            shop.apply_discount(order.id, raw["code"])
        if raw.get("paid", True):
            shop.checkout(order.id)
    return shop


def _cmd_item(shop, args, out):
    item = shop.find_item(args.sku)
    if item is None:
        out.write("unknown item: %s\n" % args.sku.strip().upper())
        return 1
    out.write("%s  %s  %s  %s  stock=%d\n" % (item.sku, item.name, shop.format_money(item.price), item.category, item.stock))
    return 0


def _cmd_stock(shop, args, out):
    items = shop.low_stock() if args.low else shop.repo.items()
    for item in items:
        out.write("%s  %d\n" % (item.sku, item.stock))
    return 0


def _cmd_report(shop, args, out):
    reports = shop.reports
    if args.kind == "sales":
        out.write(reports.sales_csv() if args.csv else reports.sales_text())
    else:
        out.write(reports.stock_csv() if args.csv else reports.stock_text())
    return 0


def _cmd_order(shop, args, out):
    order = shop.create_order(args.customer)
    for spec in args.lines:
        sku, _, qty = spec.partition(":")
        shop.add_line(order.id, sku, int(qty or "1"))
    if args.code:
        shop.apply_discount(order.id, args.code)
    totals = shop.checkout(order.id)
    for name in ("subtotal", "discount", "tax", "total"):
        out.write("%-9s %s\n" % (name, shop.format_money(getattr(totals, name))))
    return 0


COMMANDS = {"item": _cmd_item, "stock": _cmd_stock, "report": _cmd_report, "order": _cmd_order}


def main(argv=None, out=None):
    out = out if out is not None else sys.stdout
    args = _parser().parse_args(argv)
    try:
        shop = _load(args.catalog)
        return COMMANDS[args.command](shop, args, out)
    except ShopError as e:
        out.write("error: %s\n" % e)
        return 2


if __name__ == "__main__":
    sys.exit(main())
