"""miniq: a tiny SQL-like query engine over in-memory CSV tables (see README.md)."""

from .errors import QueryError, Result
from .executor import execute
from .parser import parse
from .planner import check
from .table import load_csv

__all__ = ["QueryError", "Result", "query"]


def query(sql, tables):
    """Run ``sql`` against ``tables`` (``{name: csv_text}``) and return a ``Result``."""
    q = parse(sql)
    table = load_csv(tables[q.table]) if q.table in tables else None
    grouped = check(q, table)
    columns, rows = execute(q, table, grouped)
    return Result(columns, rows)
