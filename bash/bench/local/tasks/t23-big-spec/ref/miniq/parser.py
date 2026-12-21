"""Recursive-descent parser: tokens -> ``nodes.Query``."""

from .errors import QueryError
from .lexer import AGGREGATES, number_value, tokenize
from .nodes import Agg, BoolOp, Column, Compare, IsNull, Like, Literal, Not, OrderKey, Query, SelectItem

COMPARISONS = ("=", "!=", "<>", "<", "<=", ">", ">=")


class Parser:
    def __init__(self, sql):
        self.tokens = tokenize(sql)
        self.i = 0

    # -- token helpers -------------------------------------------------------

    def peek(self):
        return self.tokens[self.i]

    def advance(self):
        tok = self.tokens[self.i]
        self.i += 1
        return tok

    def fail(self, tok=None):
        tok = tok or self.peek()
        what = "end of input" if tok.type == "EOF" else repr(tok.value)
        raise QueryError("syntax", "unexpected " + what, tok.pos)

    def accept(self, type_, value=None):
        tok = self.peek()
        if tok.type == type_ and (value is None or tok.value == value):
            return self.advance()
        return None

    def expect(self, type_, value=None):
        return self.accept(type_, value) or self.fail()

    # -- grammar -------------------------------------------------------------

    def query(self):
        self.expect("KW", "SELECT")
        items, star_pos = None, None
        star = self.accept("OP", "*")
        if star:
            star_pos = star.pos
        else:
            items = [self.select_item()]
            while self.accept("OP", ","):
                items.append(self.select_item())
        self.expect("KW", "FROM")
        table = self.expect("IDENT")
        q = Query(items, star_pos, table.value, table.pos)
        if self.accept("KW", "WHERE"):
            q.where = self.condition()
        if self.accept("KW", "GROUP"):
            self.expect("KW", "BY")
            q.group_by = [self.column()]
            while self.accept("OP", ","):
                q.group_by.append(self.column())
        if self.accept("KW", "HAVING"):
            q.having = self.condition()
        if self.accept("KW", "ORDER"):
            self.expect("KW", "BY")
            q.order_by = [self.order_key()]
            while self.accept("OP", ","):
                q.order_by.append(self.order_key())
        if self.accept("KW", "LIMIT"):
            q.limit = self.count()
            if self.accept("KW", "OFFSET"):
                q.offset = self.count()
        if self.peek().type != "EOF":
            self.fail()
        return q

    def count(self):
        tok = self.peek()
        if tok.type != "NUM" or tok.value.startswith("-") or "." in tok.value:
            self.fail()
        self.advance()
        return int(tok.value)

    def column(self):
        tok = self.expect("IDENT")
        return Column(tok.value, tok.pos)

    def aggregate(self):
        func = self.advance()
        self.expect("OP", "(")
        arg = None
        if not (func.value == "COUNT" and self.accept("OP", "*")):
            arg = self.column()
        self.expect("OP", ")")
        return Agg(func.value, arg, func.pos)

    def is_aggregate(self):
        tok = self.peek()
        return tok.type == "KW" and tok.value in AGGREGATES

    def select_item(self):
        expr = self.aggregate() if self.is_aggregate() else self.column()
        alias = None
        if self.accept("KW", "AS"):
            alias = self.expect("IDENT").value
        return SelectItem(expr, alias)

    def order_key(self):
        expr = self.aggregate() if self.is_aggregate() else self.column()
        desc = False
        if self.accept("KW", "DESC"):
            desc = True
        else:
            self.accept("KW", "ASC")
        return OrderKey(expr, desc)

    def condition(self):
        items = [self.conjunction()]
        while self.accept("KW", "OR"):
            items.append(self.conjunction())
        return items[0] if len(items) == 1 else BoolOp("OR", items)

    def conjunction(self):
        items = [self.negation()]
        while self.accept("KW", "AND"):
            items.append(self.negation())
        return items[0] if len(items) == 1 else BoolOp("AND", items)

    def negation(self):
        tok = self.accept("KW", "NOT")
        if tok:
            return Not(self.negation(), tok.pos)
        return self.atom()

    def atom(self):
        if self.accept("OP", "("):
            inner = self.condition()
            self.expect("OP", ")")
            return inner
        left = self.operand()
        tok = self.peek()
        if tok.type == "OP" and tok.value in COMPARISONS:
            self.advance()
            op = "!=" if tok.value == "<>" else tok.value
            return Compare(op, left, self.operand(), tok.pos)
        if tok.type == "KW" and tok.value in ("NOT", "LIKE"):
            negated = bool(self.accept("KW", "NOT"))
            like = self.expect("KW", "LIKE")
            pattern = self.expect("STR")
            return Like(left, pattern.value, negated, like.pos)
        if tok.type == "KW" and tok.value == "IS":
            self.advance()
            negated = bool(self.accept("KW", "NOT"))
            self.expect("KW", "NULL")
            return IsNull(left, negated, tok.pos)
        self.fail()

    def operand(self):
        tok = self.peek()
        if tok.type == "IDENT":
            return self.column()
        if tok.type == "NUM":
            self.advance()
            return Literal(number_value(tok.value), tok.pos)
        if tok.type == "STR":
            self.advance()
            return Literal(tok.value, tok.pos)
        if self.is_aggregate():
            return self.aggregate()
        self.fail()


def parse(sql):
    return Parser(sql).query()
