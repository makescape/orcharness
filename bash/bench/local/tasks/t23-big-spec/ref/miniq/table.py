"""CSV loading with per-value typing."""

import csv
import io
import re
from fractions import Fraction

_INT = re.compile(r"-?[0-9]+")
_DEC = re.compile(r"-?[0-9]+\.[0-9]+")


def typed(text):
    if text == "":
        return None
    if _INT.fullmatch(text):
        return int(text)
    if _DEC.fullmatch(text):
        return Fraction(text)
    return text


class Table:
    def __init__(self, columns, rows):
        self.columns = columns
        self.index = {name: i for i, name in enumerate(columns)}
        self.rows = rows


def load_csv(text):
    records = [r for r in csv.reader(io.StringIO(text, newline="")) if r]
    if not records:
        return Table([], [])
    header, body = records[0], records[1:]
    rows = []
    for n, record in enumerate(body, 2):
        if len(record) != len(header):
            raise ValueError("CSV record %d has %d fields, expected %d" % (n, len(record), len(header)))
        rows.append(tuple(typed(v) for v in record))
    return Table(header, rows)
