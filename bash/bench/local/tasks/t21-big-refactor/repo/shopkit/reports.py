"""Reports over the catalog and the paid orders."""

from decimal import Decimal

from .config import CONFIG
from .money import round_money

SALES_COLUMNS = ("category", "quantity", "revenue")
STOCK_COLUMNS = ("sku", "name", "category", "stock", "value", "status")


def _cell(value):
    if value is None:
        return ""
    if isinstance(value, Decimal):
        return str(round_money(value))
    return str(value)


def format_table(rows, columns):
    """Fixed-width text table, columns separated by two spaces."""
    cells = [[str(c) for c in columns]] + [[_cell(row.get(c)) for c in columns] for row in rows]
    widths = [max(len(r[i]) for r in cells) for i in range(len(columns))]
    out = []
    for r in cells:
        out.append("  ".join(v.ljust(w) for v, w in zip(r, widths)).rstrip())
    return "\n".join(out) + "\n"


class ReportService:
    def __init__(self, repo):
        self.repo = repo

    def sales_by_category(self):
        """Quantity and revenue of paid orders per category, by category."""
        acc = {}
        for order in self.repo.orders(status="paid"):
            for line in order.lines:
                try:
                    category = self.repo.get_item(line.sku).category
                except KeyError:
                    category = "general"
                qty, revenue = acc.get(category, (0, Decimal("0")))
                acc[category] = (qty + line.qty, revenue + line.total)
        return [
            {"category": c, "quantity": acc[c][0], "revenue": round_money(acc[c][1])}
            for c in sorted(acc)
        ]

    def stock_report(self):
        limit = CONFIG.low_stock_threshold
        rows = []
        for item in self.repo.items():
            rows.append({
                "sku": item.sku,
                "name": item.name,
                "category": item.category,
                "stock": item.stock,
                "value": round_money(item.price * item.stock),
                "status": "low" if item.stock <= limit else "ok",
            })
        return rows

    def top_items(self, n=3):
        """Best sellers of paid orders: (sku, quantity), most sold first,
        ties broken by SKU."""
        sold = {}
        for order in self.repo.orders(status="paid"):
            for line in order.lines:
                sold[line.sku] = sold.get(line.sku, 0) + line.qty
        return sorted(sold.items(), key=lambda kv: (-kv[1], kv[0]))[:n]

    def sales_text(self):
        return format_table(self.sales_by_category(), SALES_COLUMNS)

    def stock_text(self):
        return format_table(self.stock_report(), STOCK_COLUMNS)
