"""Semantic checks: table and column names, aggregate placement, grouping."""

from .errors import QueryError
from .nodes import Agg, BoolOp, Column, Compare, IsNull, Like, Not


def _walk(node):
    """Column and Agg nodes of a condition, an operand or an order key expression."""
    if isinstance(node, (Column, Agg)):
        yield node
    elif isinstance(node, Compare):
        yield from _walk(node.left)
        yield from _walk(node.right)
    elif isinstance(node, (Like, IsNull)):
        yield from _walk(node.operand)
    elif isinstance(node, BoolOp):
        for item in node.items:
            yield from _walk(item)
    elif isinstance(node, Not):
        yield from _walk(node.item)


def is_grouped(q):
    if q.group_by or q.having is not None:
        return True
    exprs = [i.expr for i in (q.items or [])] + [k.expr for k in q.order_by]
    return any(isinstance(e, Agg) for e in exprs)


def check(q, table):
    """Raise the error of the leftmost faulty name (the table first)."""
    if table is None:
        raise QueryError("name", "unknown table %r" % q.table, q.table_pos)
    grouped = is_grouped(q)
    group_names = {c.name for c in q.group_by}
    aliases = {}
    for i, item in enumerate(q.items or []):
        if item.alias is not None:
            aliases.setdefault(item.alias, i)
    errors = []

    def name_ok(col):
        if col.name not in table.index:
            errors.append(QueryError("name", "unknown column %r" % col.name, col.pos))
            return False
        return True

    def check_expr(node, clause):
        for n in _walk(node):
            if isinstance(n, Agg):
                if clause == "where":
                    errors.append(QueryError("group", "aggregate in WHERE", n.pos))
                if n.arg is not None:
                    name_ok(n.arg)
            elif name_ok(n) and grouped and clause != "where" and n.name not in group_names:
                errors.append(QueryError("group", "column %r must appear in GROUP BY" % n.name, n.pos))

    if q.items is None:
        if grouped:
            errors.append(QueryError("group", "SELECT * in a grouped query", q.star_pos))
    else:
        for item in q.items:
            check_expr(item.expr, "select")
    if q.where is not None:
        check_expr(q.where, "where")
    for col in q.group_by:
        name_ok(col)
    if q.having is not None:
        check_expr(q.having, "having")
    for key in q.order_by:
        if isinstance(key.expr, Column) and key.expr.name in aliases:
            key.output_index = aliases[key.expr.name]
        else:
            check_expr(key.expr, "order")
    if errors:
        raise min(errors, key=lambda e: e.pos)
    return grouped
