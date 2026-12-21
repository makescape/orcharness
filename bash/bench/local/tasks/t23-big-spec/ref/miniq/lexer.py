"""Tokenizer."""

import re
from collections import namedtuple
from fractions import Fraction

from .errors import QueryError

Token = namedtuple("Token", "type value pos")  # type: KW IDENT NUM STR OP EOF

AGGREGATES = ("COUNT", "SUM", "MIN", "MAX", "AVG")
KEYWORDS = frozenset((
    "SELECT", "FROM", "WHERE", "AND", "OR", "NOT", "LIKE", "IS", "NULL", "GROUP", "BY",
    "HAVING", "ORDER", "ASC", "DESC", "LIMIT", "OFFSET", "AS") + AGGREGATES)

_WORD = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
_NUMBER = re.compile(r"-?[0-9]+(?:\.[0-9]+)?")
_OPS2 = ("<=", ">=", "!=", "<>")
_OPS1 = "=<>(),*"


def number_value(text):
    return Fraction(text) if "." in text else int(text)


def tokenize(sql):
    tokens = []
    i, n = 0, len(sql)
    while i < n:
        c = sql[i]
        if c in " \t\r\n":
            i += 1
            continue
        m = _WORD.match(sql, i)
        if m:
            word = m.group()
            if word.upper() in KEYWORDS:
                tokens.append(Token("KW", word.upper(), i))
            else:
                tokens.append(Token("IDENT", word, i))
            i = m.end()
            continue
        m = _NUMBER.match(sql, i)
        if m:
            tokens.append(Token("NUM", m.group(), i))
            i = m.end()
            continue
        if c == "'":
            j, chars = i + 1, []
            while True:
                if j >= n:
                    raise QueryError("syntax", "unterminated string", i)
                if sql[j] == "'":
                    if sql.startswith("''", j):
                        chars.append("'")
                        j += 2
                        continue
                    break
                chars.append(sql[j])
                j += 1
            tokens.append(Token("STR", "".join(chars), i))
            i = j + 1
            continue
        if sql[i:i + 2] in _OPS2:
            tokens.append(Token("OP", sql[i:i + 2], i))
            i += 2
            continue
        if c in _OPS1:
            tokens.append(Token("OP", c, i))
            i += 1
            continue
        raise QueryError("syntax", "unexpected character %r" % c, i)
    tokens.append(Token("EOF", None, n))
    return tokens
