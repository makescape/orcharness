# shopkit

A small in-memory shop: catalog, stock, orders, discounts, taxes and reports.
Pure Python 3 standard library. Amounts are `Decimal`, rounded to the cent
(halves away from zero).

Run the tests with `python3 -m unittest discover -s tests`.

## Layout

| Module | Role |
|---|---|
| `config.py` | shop settings |
| `money.py` | `Decimal` helpers (`round_money`, `percent_of`, `format_money`) |
| `models.py` | `Item`, `OrderLine`, `Order`, `Totals` |
| `errors.py` | `ShopError` and its subclasses |
| `repository.py` | `InMemoryRepository` (items and orders) |
| `inventory.py` | `InventoryService`: add items, restock, reserve, release, low stock |
| `pricing.py` | `PricingService`: unit prices (bulk discount), subtotals |
| `taxes.py` | `TaxCalculator`: tax per line, by product category |
| `discounts.py` | `DiscountService`: discount codes |
| `orders.py` | `OrderService`: order life cycle |
| `reports.py` | `ReportService`: sales and stock reports |
| `shop.py` | `Shop`: facade that wires everything together |
| `cli.py` | command line (`python3 -m shopkit --catalog FILE ...`) |

## Rules

- SKUs are case-insensitive and surrounding blanks are ignored (`" ab-1 "` is `AB-1`).
- Ordering 10 units or more of an item (`bulk_threshold`) takes `bulk_discount_pct` (5 %) off its unit price.
- Tax is computed per line, on the line total, at the rate of the item's category
  (`tax_rates`, else `default_tax_rate`). Discounts do not reduce the tax base.
- Percentage discount codes are capped at `max_discount_pct`; a fixed discount never exceeds the subtotal.
- Checkout checks the stock of every line before taking anything out: a failed checkout changes nothing.
- Cancelling a paid order puts its stock back.
- An item is "low" when its stock is at or below `low_stock_threshold`.

Settings and defaults: `currency="EUR"`, `default_tax_rate=0.20`,
`tax_rates={"food": 0.055, "books": 0.055}`, `low_stock_threshold=5`, `max_discount_pct=50`,
`bulk_threshold=10`, `bulk_discount_pct=5`.

## Version 2.0 (planned API)

The 1.x API reads its settings from the process-wide `shopkit.config.CONFIG` object and
looks items up with `get_item(sku)`, which raises `KeyError`. Version 2.0 changes this:

### Settings are injected

- `shopkit.config.Settings` is a frozen dataclass with the fields and defaults listed above,
  plus `tax_rate_for(category)`, `with_changes(**changes)` and the class method
  `Settings.from_dict(data)` (same conversions and same `ValueError` on unknown keys as
  `Config.load`). It is also exported as `shopkit.Settings`.
- `CONFIG` and the `Config` class are removed. No module of the package keeps settings in a
  module-level variable or uses a `global` statement: every object gets its settings from its
  constructor. Two shops with different settings can live side by side in the same process.
- Constructors:
  - `Shop(settings=None, audit=None)`: `None` means `Settings()` and a new `AuditLog()`;
    exposed as `shop.settings` and `shop.audit`.
  - `Shop.from_catalog(data, audit=None)` builds its settings with `Settings.from_dict(data.get("settings"))`.
  - `InventoryService(repo, settings, audit)`, `PricingService(settings)`, `TaxCalculator(settings)`,
    `DiscountService(settings, codes=None)`, `OrderService(repo, inventory, pricing, taxes, discounts, audit)`,
    `ReportService(repo, settings)`.

### `find_item` replaces `get_item`

`find_item(sku, *, default=None)` on `InMemoryRepository` and on `Shop` returns the item for the
normalized SKU, or `default` when the SKU is unknown or blank. It never raises `KeyError`, and
`default` is keyword-only. `get_item` is removed everywhere (package, CLI and tests). The CLI
behaviour does not change: `item SKU` on an unknown SKU prints `unknown item: SKU` (normalized SKU)
and exits with status 1.

### Audit log

`shopkit/audit.py` provides `AuditEntry` (frozen dataclass with the fields `seq`, `action`, `target`,
`details` in this order) and `AuditLog` (`entries` list, `record(action, target, **details)` returning
the new entry, `actions()`, `for_target(target)`, `len()`). `seq` starts at 1 and grows by one per
entry. Every successful operation that changes the stock or an order records exactly the entries
below, in this order; a failed operation (any exception) records nothing, and read-only operations
(totals, lookups, reports) record nothing.

| Operation | action | target | details |
|---|---|---|---|
| add an item | `item.added` | SKU | `name`, `stock` |
| restock | `stock.restocked` | SKU | `qty`, `stock` (after) |
| reserve stock | `stock.reserved` | SKU | `qty`, `stock` (after) |
| release stock | `stock.released` | SKU | `qty`, `stock` (after) |
| create an order | `order.created` | order id | `customer` (stripped) |
| add a line | `order.line_added` | order id | `sku` (normalized), `qty` (units added) |
| remove a line | `order.line_removed` | order id | `sku` |
| apply a discount | `order.discount_applied` | order id | `code` (normalized) |
| checkout | one `stock.reserved` per line in line order, then `order.paid` | order id | `total` (string, e.g. `"16.41"`) |
| cancel | for a paid order one `stock.released` per line in line order, then `order.cancelled` | order id | `refunded` (bool) |

### CSV export

`shopkit.reports.to_csv(rows, columns, *, delimiter=",")` renders a list of dicts as CSV text:
a header record with the column names, then one record per row (a missing key or `None` is an
empty field; a `Decimal` is written rounded to the cent, e.g. `2.50`; anything else with `str()`).
Every record, the last one included, ends with `\r\n`. A field (header names included) is enclosed
in double quotes when it contains the delimiter, a double quote, `\r` or `\n`, or when it starts
or ends with a space; inside a quoted field each double quote is doubled. An empty field is never
quoted. `ReportService.sales_csv(delimiter=",")` and `stock_csv(delimiter=",")` export
`sales_by_category()` (columns `category,quantity,revenue`) and `stock_report()` (columns
`sku,name,category,stock,value,status`). The CLI gains `report sales --csv` and `report stock --csv`.
