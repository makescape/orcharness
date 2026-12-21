"""Query execution over a loaded table."""

import re
from fractions import Fraction

from .errors import QueryError
from .nodes import Agg, BoolOp, Column, Compare, IsNull, Like, Literal, Not


def is_number(v):
    return isinstance(v, (int, Fraction)) and not isinstance(v, bool)


class RowContext:
    def __init__(self, table, row):
        self.table, self.row = table, row

    def column(self, name):
        return self.row[self.table.index[name]]

    def aggregate(self, node):
        raise AssertionError("aggregate outside a group")


class GroupContext:
    def __init__(self, table, rows):
        self.table, self.rows = table, rows

    def column(self, name):
        # Only GROUP BY columns reach here: equal on every row of the group.
        return self.rows[0][self.table.index[name]] if self.rows else None

    def aggregate(self, node):
        if node.arg is None:
            return len(self.rows)
        i = self.table.index[node.arg.name]
        values = [r[i] for r in self.rows if r[i] is not None]
        if node.func == "COUNT":
            return len(values)
        if not values:
            return None
        numbers = all(is_number(v) for v in values)
        if node.func in ("SUM", "AVG"):
            if not numbers:
                raise QueryError("type", "%s of non-numbers" % node.func, node.pos)
            total = sum(values)
            return total if node.func == "SUM" else Fraction(total) / len(values)
        if not numbers and not all(isinstance(v, str) for v in values):
            raise QueryError("type", "%s of mixed types" % node.func, node.pos)
        return min(values) if node.func == "MIN" else max(values)


def value(node, ctx):
    if isinstance(node, Literal):
        return node.value
    if isinstance(node, Column):
        return ctx.column(node.name)
    return ctx.aggregate(node)


def like_regex(pattern):
    parts = []
    for ch in pattern:
        parts.append(".*" if ch == "%" else "." if ch == "_" else re.escape(ch))
    return re.compile("".join(parts), re.DOTALL)


_OPS = {
    "=": lambda a, b: a == b, "!=": lambda a, b: a != b, "<": lambda a, b: a < b,
    "<=": lambda a, b: a <= b, ">": lambda a, b: a > b, ">=": lambda a, b: a >= b,
}


def truth(node, ctx):
    """Two-valued logic, every sub-expression evaluated left to right."""
    if isinstance(node, BoolOp):
        results = [truth(item, ctx) for item in node.items]
        return all(results) if node.op == "AND" else any(results)
    if isinstance(node, Not):
        return not truth(node.item, ctx)
    if isinstance(node, IsNull):
        return (value(node.operand, ctx) is None) != node.negated
    if isinstance(node, Like):
        v = value(node.operand, ctx)
        if v is None:
            return False
        if not isinstance(v, str):
            raise QueryError("type", "LIKE on a number", node.pos)
        return (like_regex(node.pattern).fullmatch(v) is not None) != node.negated
    left, right = value(node.left, ctx), value(node.right, ctx)
    if left is None or right is None:
        return False
    if is_number(left) != is_number(right):
        raise QueryError("type", "cannot compare a number with a string", node.pos)
    return _OPS[node.op](left, right)


def sort_key(v):
    if v is None:
        return (0, 0)
    if is_number(v):
        return (1, v)
    return (2, v)


def execute(q, table, grouped):
    rows = table.rows
    if q.where is not None:
        rows = [r for r in rows if truth(q.where, RowContext(table, r))]
    if grouped:
        if q.group_by:
            idx = [table.index[c.name] for c in q.group_by]
            groups = {}
            for r in rows:
                groups.setdefault(tuple(r[i] for i in idx), []).append(r)
            contexts = [GroupContext(table, g) for g in groups.values()]
        else:
            contexts = [GroupContext(table, rows)]
        if q.having is not None:
            contexts = [c for c in contexts if truth(q.having, c)]
    else:
        contexts = [RowContext(table, r) for r in rows]

    if q.items is None:
        columns = list(table.columns)
        out = [(c.row, c) for c in contexts]
    else:
        columns = [item.name for item in q.items]
        out = [(tuple(value(item.expr, c) for item in q.items), c) for c in contexts]

    for key in reversed(q.order_by):
        if key.output_index is not None:
            keyf = lambda pair, k=key: sort_key(pair[0][k.output_index])  # noqa: E731
        else:
            keyf = lambda pair, k=key: sort_key(value(k.expr, pair[1]))  # noqa: E731
        out.sort(key=keyf, reverse=key.desc)

    result = [pair[0] for pair in out]
    if q.limit is not None:
        result = result[q.offset:q.offset + q.limit]
    return columns, result
