"""Errors and result type."""

from collections import namedtuple

Result = namedtuple("Result", "columns rows")


class QueryError(Exception):
    """``kind`` is "syntax", "name", "type" or "group"; ``pos`` is the
    0-based offset in the query text of the token at fault."""

    def __init__(self, kind, message, pos):
        super().__init__("%s error at %d: %s" % (kind, pos, message))
        self.kind = kind
        self.message = message
        self.pos = pos
