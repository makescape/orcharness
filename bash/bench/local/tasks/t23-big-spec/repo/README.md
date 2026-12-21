# miniq

`miniq` is a tiny SQL-like query engine over CSV tables held in memory. Pure Python 3
standard library. This document is the specification: every rule below is tested.

## API

```python
import miniq
res = miniq.query("SELECT name, age FROM people WHERE age >= 30 ORDER BY age DESC",
                  {"people": "name,age\nAnn,34\nBob,27\n"})
res.columns  # ['name', 'age']
res.rows     # [('Ann', 34)]
```

- `miniq.query(sql, tables)`: `tables` maps a table name to its CSV text. Returns a
  `miniq.Result` named tuple `(columns, rows)`: `columns` is a list of output column names,
  `rows` a list of tuples.
- Errors raise `miniq.QueryError` with two attributes: `kind` (`"syntax"`, `"name"`, `"type"`
  or `"group"`) and `pos`, the 0-based character offset in `sql` of the token at fault
  (`len(sql)` when the fault is the end of the input). The message text is free.

## Tables and values

- CSV text follows the usual rules (Python's `csv` module, default dialect): fields may be
  quoted with `"`, lines end with LF or CRLF, empty records are ignored. The first record is the
  header: it gives the column names, in order.
- Each field is typed on its own, never per column:
  - the empty string is `NULL` (Python `None`);
  - `-?[0-9]+` is an integer (`int`);
  - `-?[0-9]+\.[0-9]+` is an exact decimal (`fractions.Fraction`, e.g. `1.50` is `Fraction(3, 2)`);
  - anything else is a string, kept exactly as written (no trimming).
- Integers and decimals are both numbers. Results return the values with these Python types.

## Lexical rules

- Blanks (space, tab, CR, LF) separate tokens and are otherwise ignored.
- Keywords are case-insensitive and reserved: `SELECT FROM WHERE AND OR NOT LIKE IS NULL GROUP BY
  HAVING ORDER ASC DESC LIMIT OFFSET AS COUNT SUM MIN MAX AVG`.
- Identifiers (table, column and alias names) match `[A-Za-z_][A-Za-z0-9_]*`, are not keywords,
  and are case-sensitive.
- Number literals match `-?[0-9]+(\.[0-9]+)?` (the `-` is part of the literal and must be
  followed by a digit) and are typed like CSV values.
- String literals are enclosed in single quotes; `''` inside stands for one quote. A string
  that is not closed is a syntax error at its opening quote.
- Operators: `=`, `!=`, `<>` (same as `!=`), `<`, `<=`, `>`, `>=`, and the punctuation `(`, `)`,
  `,`, `*`. Any other character is a syntax error at that character.

## Grammar

```
query      := SELECT select FROM name [WHERE cond] [GROUP BY name {"," name}] [HAVING cond]
              [ORDER BY key {"," key}] [LIMIT count [OFFSET count]]
select     := "*" | item {"," item}
item       := (name | aggregate) [AS name]
aggregate  := COUNT "(" "*" ")" | (COUNT | SUM | MIN | MAX | AVG) "(" name ")"
key        := (name | aggregate) [ASC | DESC]
cond       := conj {OR conj}
conj       := neg {AND neg}
neg        := NOT neg | atom
atom       := "(" cond ")" | operand cmp operand | operand [NOT] LIKE string | operand IS [NOT] NULL
operand    := name | number | string | aggregate
cmp        := "=" | "!=" | "<>" | "<" | "<=" | ">" | ">="
count      := an integer literal without "-"
```

The clauses must appear in this order and the whole input must be consumed. A syntax error is
reported at the first token that cannot continue a valid query (`pos` of that token, or
`len(sql)` if the input ended too early). `NULL` is only valid after `IS` / `IS NOT`; the
pattern of `LIKE` must be a string literal; `OFFSET` is only valid after `LIMIT`.

## Names and grouping (checked before any row is read)

- An unknown table is a `name` error at the table name. It is reported before any other
  name or grouping error.
- An unknown column is a `name` error at that column.
- A query is **grouped** when it has a `GROUP BY` or a `HAVING` clause, or when an aggregate
  appears in the select list or in `ORDER BY`.
- An aggregate in `WHERE` is a `group` error at the aggregate's function name.
- In a grouped query, a column used in the select list, in `HAVING` or in `ORDER BY` outside an
  aggregate must be one of the `GROUP BY` columns, else it is a `group` error at that column;
  `SELECT *` is a `group` error at the `*`.
- In `ORDER BY`, a bare name that equals an alias defined with `AS` in the select list refers to
  that output column (aliases win over table columns). Any other name is a table column.
- When several of these errors exist, the one whose token comes first in the query is
  reported (the unknown table always first).

## Evaluation

Processing order: rows are filtered by `WHERE` in table order; then, for a grouped query, rows
are grouped and groups filtered by `HAVING` in group order; then the select list is computed
for each remaining row or group (items left to right); then the output is sorted and cut by
`LIMIT` / `OFFSET`.

Conditions use two-valued logic (true or false):

- `a cmp b`: false if either side is NULL. Two numbers compare numerically (an integer and a
  decimal compare by value); two strings compare by Unicode code points (case-sensitive). A
  number against a string is a `type` error at the comparison operator.
- `x LIKE 'p'`: false if `x` is NULL; a type error at the `LIKE` keyword if `x` is a number.
  The pattern must match the whole string, case-sensitively: `%` matches any sequence of
  characters (possibly empty), `_` exactly one character, every other character itself.
  `x NOT LIKE 'p'` is the negation, except that it is also false when `x` is NULL.
- `x IS NULL`, `x IS NOT NULL`.
- `NOT`, `AND`, `OR` with the usual precedence (`NOT` binds tightest, then `AND`, then `OR`).
  Every sub-condition is evaluated, left to right, even when the result is already known
  (no short-circuit), so a type error anywhere in a condition is always raised.
- Type errors are raised at the first row (or group) where they occur, in processing order.

## Grouping and aggregates

- `GROUP BY` puts rows with equal values of the listed columns in the same group (NULL equals
  NULL here). Groups come out in order of their first row. A grouped query without `GROUP BY`
  has exactly one group holding all filtered rows, even when there are none; with `GROUP BY`,
  no row means no group.
- In a group, a `GROUP BY` column has the group's value.
- `COUNT(*)` counts the rows of the group; `COUNT(col)` counts its non-NULL values.
- `SUM`, `AVG`, `MIN`, `MAX` ignore NULLs and return NULL when no value is left.
- `SUM(col)` is the exact sum; `AVG(col)` is the exact mean as a `Fraction` (never a float).
  Both raise a `type` error at the function name if a non-NULL value is a string.
- `MIN` / `MAX` work on numbers or on strings; a mix of both is a `type` error at the function
  name.

## Output

- `SELECT *` returns the table's columns in header order. Otherwise one column per item, named by
  its alias if any, else by the column name, else by the aggregate written as `FUNC(arg)` with the
  function name in upper case and the argument as written: `COUNT(*)`, `SUM(price)`.
- Without `ORDER BY`, rows keep table order (groups: order of first row).
- `ORDER BY` sorts by the keys in order; each key is ascending unless `DESC`. Ordering of values:
  NULL first, then numbers, then strings (so in `DESC`, strings first and NULL last). The sort is
  stable: rows equal on every key keep their previous order. A key may be any column of the
  table in a non-grouped query, even if it is not selected; in a grouped query it may be a
  `GROUP BY` column, an alias, or any aggregate (selected or not).
- `LIMIT n OFFSET m` skips the first `m` sorted rows (default 0) and keeps at most `n`.

## Layout

Put the implementation in the `miniq` package; split it in modules (for instance a lexer, a
parser, a planner that does the name and grouping checks, an executor). `miniq.query`,
`miniq.QueryError` and `miniq.Result` are the public API. Run the tests with
`python3 -m unittest discover -s tests`.
