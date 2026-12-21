"""Reports over the catalog and the paid orders."""

from decimal import Decimal

from .money import round_money

SALES_COLUMNS = ("category", "quantity", "revenue")
STOCK_COLUMNS = ("sku", "name", "category", "stock", "value", "status")


def _cell(value):
    if value is None:
        return ""
    if isinstance(value, Decimal):
        return str(round_money(value))
    return str(value)


def to_csv(rows, columns, *, delimiter=","):
    """Render ``rows`` (dicts) as CSV text, header first.

    Every record ends with CRLF. A field is quoted when it contains the
    delimiter, a double quote, CR or LF, or starts or ends with a space;
    inner double quotes are doubled. Empty fields are never quoted.
    """
    def field(value):
        text = _cell(value)
        if text and (
            delimiter in text or '"' in text or "\r" in text or "\n" in text
            or text[0] == " " or text[-1] == " "
        ):
            return '"' + text.replace('"', '""') + '"'
        return text

    lines = [delimiter.join(field(c) for c in columns)]
    for row in rows:
        lines.append(delimiter.join(field(row.get(c)) for c in columns))
    return "".join(line + "\r\n" for line in lines)


def format_table(rows, columns):
    """Fixed-width text table, columns separated by two spaces."""
    cells = [[str(c) for c in columns]] + [[_cell(row.get(c)) for c in columns] for row in rows]
    widths = [max(len(r[i]) for r in cells) for i in range(len(columns))]
    out = []
    for r in cells:
        out.append("  ".join(v.ljust(w) for v, w in zip(r, widths)).rstrip())
    return "\n".join(out) + "\n"


class ReportService:
    def __init__(self, repo, settings):
        self.repo = repo
        self.settings = settings

    def sales_by_category(self):
        """Quantity and revenue of paid orders per category, by category."""
        acc = {}
        for order in self.repo.orders(status="paid"):
            for line in order.lines:
                item = self.repo.find_item(line.sku)
                category = item.category if item is not None else "general"
                qty, revenue = acc.get(category, (0, Decimal("0")))
                acc[category] = (qty + line.qty, revenue + line.total)
        return [
            {"category": c, "quantity": acc[c][0], "revenue": round_money(acc[c][1])}
            for c in sorted(acc)
        ]

    def stock_report(self):
        limit = self.settings.low_stock_threshold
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

    def sales_csv(self, delimiter=","):
        return to_csv(self.sales_by_category(), SALES_COLUMNS, delimiter=delimiter)

    def stock_csv(self, delimiter=","):
        return to_csv(self.stock_report(), STOCK_COLUMNS, delimiter=delimiter)
