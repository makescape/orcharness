"""Invoices: billed tasks are charged ``duration * hours_per_day * rate``."""

from dataclasses import dataclass, field
from decimal import ROUND_HALF_UP, Decimal

CENT = Decimal("0.01")
DEFAULT_VAT = Decimal("0.20")


def money(value):
    """Round to the cent, halves away from zero (2.125 -> 2.13)."""
    return Decimal(value).quantize(CENT, rounding=ROUND_HALF_UP)


@dataclass
class InvoiceLine:
    task_id: str
    title: str
    hours: Decimal
    rate: Decimal
    amount: Decimal


@dataclass
class Invoice:
    project: str
    lines: list = field(default_factory=list)
    subtotal: Decimal = Decimal("0.00")
    vat: Decimal = Decimal("0.00")
    total: Decimal = Decimal("0.00")


def build_invoice(project, vat_rate=DEFAULT_VAT, tag=None):
    """One line per billed task (``rate`` set), in insertion order; only the
    tasks carrying ``tag`` when it is given. Each line amount is rounded to
    the cent; VAT is computed on the subtotal and rounded once."""
    invoice = Invoice(project.name)
    for task in project:
        if task.rate is None or (tag is not None and tag not in task.tags):
            continue
        hours = project.hours_per_day * task.duration
        invoice.lines.append(InvoiceLine(task.id, task.title, hours, task.rate, money(hours * task.rate)))
    invoice.subtotal = money(sum((l.amount for l in invoice.lines), Decimal("0")))
    invoice.vat = money(invoice.subtotal * Decimal(str(vat_rate)))
    invoice.total = invoice.subtotal + invoice.vat
    return invoice


def format_invoice(invoice, currency="EUR"):
    width = max([len(l.title) for l in invoice.lines] + [8])
    out = ["Invoice: %s" % invoice.project]
    for l in invoice.lines:
        out.append("%s  %s  %7s h x %8s = %10s" % (l.task_id.ljust(6), l.title.ljust(width), l.hours, l.rate, l.amount))
    out.append("%s  %10s %s" % ("Subtotal".rjust(width + 40), invoice.subtotal, currency))
    out.append("%s  %10s %s" % ("VAT".rjust(width + 40), invoice.vat, currency))
    out.append("%s  %10s %s" % ("Total".rjust(width + 40), invoice.total, currency))
    return "\n".join(out) + "\n"
