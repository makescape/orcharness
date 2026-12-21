# evaluate

`evaluate(expr: str, variables: dict | None = None) -> Fraction` computes an arithmetic expression exactly.

## Syntax

- Numbers: digits, optionally followed by `.` and at least one digit (`3`, `0.25`). A number is exact:
  `0.1` is `Fraction(1, 10)`. There is no exponent notation.
- Names: `[A-Za-z_][A-Za-z0-9_]*`. A name followed by `(` (spaces allowed between them) is a function call,
  otherwise a variable.
- Operators `+ - * / ^`, parentheses, commas between function arguments. Spaces and tabs are ignored anywhere.
- Precedence, from loosest to tightest: `+ -` (left to right), `* /` (left to right), unary `-` and `+`,
  then `^`, which is right-associative and whose right operand may itself start with a unary sign. So
  `-2^2` is `-4`, `2^3^2` is `512`, `2^-1` is `1/2`, `-(2)^2` is `-4`.
- Functions: `abs(x)` (exactly one argument), `min(...)` and `max(...)` (at least one argument).

## Errors

All errors are `CalcError` subclasses with an `int` attribute `position`: a 0-based index into `expr`.

- `ParseError` when `expr` is not a valid expression. `position` is the index of the first character that
  cannot continue a valid expression, or `len(expr)` when the expression ends too early. Examples: `"1 +"` → 3,
  `"(1"` → 2, `")"` → 0, `"1 2"` → 2, `"1."` → 1, `""` → 0, `"2 $ 3"` → 2, `"min()"` → 4.
- The whole expression is checked before anything is computed: `"1/0 +"` is a `ParseError` at 5.
- `EvalError` while computing:
  - division by zero: `position` of that `/`;
  - `^` whose exponent is not a whole number, or `0` raised to a negative power: `position` of that `^`;
  - unknown variable or unknown function, or a wrong number of arguments: `position` of the name's first character.
- `variables` maps names to `int` or `Fraction` values (a `bool` or a `float` is not accepted): anything else
  raises `ValueError` before the expression is read. `None` means no variables.
- Calculation happens left to right as written: in `1/0 + 1/0` the error is at 1.
