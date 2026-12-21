"""Syntax tree."""

from dataclasses import dataclass, field


@dataclass
class Column:
    name: str
    pos: int


@dataclass
class Literal:
    value: object
    pos: int


@dataclass
class Agg:
    func: str
    arg: Column  # None for COUNT(*)
    pos: int

    @property
    def text(self):
        return "%s(%s)" % (self.func, "*" if self.arg is None else self.arg.name)


@dataclass
class Compare:
    op: str
    left: object
    right: object
    pos: int


@dataclass
class Like:
    operand: object
    pattern: str
    negated: bool
    pos: int


@dataclass
class IsNull:
    operand: object
    negated: bool
    pos: int


@dataclass
class BoolOp:
    op: str  # "AND" or "OR"
    items: list


@dataclass
class Not:
    item: object
    pos: int


@dataclass
class SelectItem:
    expr: object  # Column or Agg
    alias: str = None

    @property
    def name(self):
        if self.alias is not None:
            return self.alias
        return self.expr.name if isinstance(self.expr, Column) else self.expr.text


@dataclass
class OrderKey:
    expr: object
    desc: bool = False
    output_index: int = None  # set by the planner when the key names an alias


@dataclass
class Query:
    items: list  # None for SELECT *
    star_pos: int
    table: str
    table_pos: int
    where: object = None
    group_by: list = field(default_factory=list)
    having: object = None
    order_by: list = field(default_factory=list)
    limit: int = None
    offset: int = 0
