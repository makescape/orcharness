"""Order life cycle: draft -> paid -> cancelled (or draft -> cancelled)."""

from .errors import InvalidOrder, InvalidQuantity, UnknownItem
from .models import Order, OrderLine, Totals, normalize_sku
from .money import round_money


class OrderService:
    def __init__(self, repo, inventory, pricing, taxes, discounts, audit):
        self.repo = repo
        self.inventory = inventory
        self.pricing = pricing
        self.taxes = taxes
        self.discounts = discounts
        self.audit = audit

    def _draft(self, order_id):
        order = self.repo.order_by_id(order_id)
        if order.status != "draft":
            raise InvalidOrder("order %s is %s, not draft" % (order.id, order.status))
        return order

    def create(self, customer):
        customer = (customer or "").strip()
        if not customer:
            raise InvalidOrder("customer is required")
        order = self.repo.save_order(Order(self.repo.next_order_id(), customer))
        self.audit.record("order.created", order.id, customer=customer)
        return order

    def add_line(self, order_id, sku, qty):
        """Add ``qty`` units of ``sku``. Adding a SKU already in the order
        merges the quantities and re-prices the line."""
        if isinstance(qty, bool) or not isinstance(qty, int) or qty <= 0:
            raise InvalidQuantity(qty)
        order = self._draft(order_id)
        item = self.repo.find_item(sku)
        if item is None:
            raise UnknownItem(sku)
        line = order.line_for(item.sku)
        if line is None:
            line = OrderLine(item.sku, 0, item.price)
            order.lines.append(line)
        line.qty += qty
        line.unit_price = self.pricing.unit_price(item, line.qty)
        self.audit.record("order.line_added", order.id, sku=item.sku, qty=qty)
        return line

    def remove_line(self, order_id, sku):
        order = self._draft(order_id)
        line = order.line_for(sku)
        if line is None:
            raise InvalidOrder("order %s has no line for %s" % (order.id, normalize_sku(sku)))
        order.lines.remove(line)
        self.audit.record("order.line_removed", order.id, sku=line.sku)

    def apply_discount(self, order_id, code):
        order = self._draft(order_id)
        order.discount_code = self.discounts.normalize(code)
        self.audit.record("order.discount_applied", order.id, code=order.discount_code)

    def totals(self, order_id):
        order = self.repo.order_by_id(order_id)
        subtotal = self.pricing.subtotal(order)
        discount = self.discounts.amount(order.discount_code, subtotal)
        tax = self.taxes.order_tax(order, self.repo)
        return Totals(subtotal, discount, tax, round_money(subtotal - discount + tax))

    def checkout(self, order_id):
        """Pay a draft order. Stock is checked for every line before anything
        is taken out, so a failed checkout leaves the stock untouched."""
        order = self._draft(order_id)
        if not order.lines:
            raise InvalidOrder("order %s is empty" % order.id)
        for line in order.lines:
            self.inventory.check_available(line.sku, line.qty)
        for line in order.lines:
            self.inventory.reserve(line.sku, line.qty)
        order.status = "paid"
        totals = self.totals(order.id)
        self.audit.record("order.paid", order.id, total=str(totals.total))
        return totals

    def cancel(self, order_id):
        """Cancel a draft or paid order; a paid order gives its stock back."""
        order = self.repo.order_by_id(order_id)
        if order.status == "cancelled":
            raise InvalidOrder("order %s is already cancelled" % order.id)
        refunded = order.status == "paid"
        if refunded:
            for line in order.lines:
                self.inventory.release(line.sku, line.qty)
        order.status = "cancelled"
        self.audit.record("order.cancelled", order.id, refunded=refunded)
        return order
