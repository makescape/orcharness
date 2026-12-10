"""Date helpers. Dates are ``datetime.date``; text dates are ISO ``YYYY-MM-DD``."""

import re
from datetime import date, timedelta

from .errors import PlanError

ONE_DAY = timedelta(days=1)
_ISO = re.compile(r"^(\d{4})-(\d{2})-(\d{2})$")


def parse_date(text):
    """Strict ISO date parser: ``"2025-03-07"`` -> ``date(2025, 3, 7)``."""
    if isinstance(text, date):
        return text
    m = _ISO.match(text or "")
    if not m:
        raise PlanError("invalid date: %r" % (text,))
    try:
        return date(int(m.group(1)), int(m.group(2)), int(m.group(3)))
    except ValueError:
        raise PlanError("invalid date: %r" % (text,)) from None


def format_date(day):
    return day.isoformat()


def week_key(day):
    """ISO week label, e.g. ``"2025-W10"``."""
    year, week, _ = day.isocalendar()
    return "%04d-W%02d" % (year, week)


def days_range(first, last):
    """Every calendar day from ``first`` to ``last``, both included."""
    day = first
    while day <= last:
        yield day
        day += ONE_DAY
