"""miniq: a tiny SQL-like query engine over in-memory CSV tables (see README.md)."""

from collections import namedtuple

__all__ = ["QueryError", "Result", "query"]

Result = namedtuple("Result", "columns rows")


class QueryError(Exception):
    """``kind`` is "syntax", "name", "type" or "group"; ``pos`` is the
    0-based offset in the query text of the token at fault."""

    def __init__(self, kind, message, pos):
        super().__init__("%s error at %d: %s" % (kind, pos, message))
        self.kind = kind
        self.message = message
        self.pos = pos


def query(sql, tables):
    """Run ``sql`` against ``tables`` (``{name: csv_text}``) and return a ``Result``."""
    raise NotImplementedError("miniq.query is not implemented yet")
