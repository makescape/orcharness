Write `calc.py` (Python 3, standard library only, do not use `eval`, `exec`, `ast.literal_eval` or `compile`) in the current directory.
It must work both as a library and as a command:
- `calc.evaluate(expr: str) -> float | int`
- `python3 calc.py "<expression>"` prints the result on stdout (an integer result is printed without decimals, e.g. `7`; a non-integer result prints as Python's `repr` of the float, e.g. `2.5`).
Grammar: decimal numbers (integers and floats like `3`, `2.5`, `.5`), binary operators `+ - * / // % **`, parentheses, unary `+` and `-`, and arbitrary whitespace.
Precedence (high to low): `**` (right-associative, binds tighter than unary minus on its left: `-2**2 == -4`, but `2**-1 == 0.5`), unary `+ -`, then `* / // %` (left-assoc), then `+ -` (left-assoc).
`/` is true division; `//` and `%` follow Python semantics (floor division / sign of the divisor), `**` follows Python semantics.
Results that are mathematically integers from integer operands stay `int` (e.g. `evaluate("2**10") == 1024` and `type` is int); any float operand or `/` yields a float.
Errors: invalid syntax (unbalanced parentheses, dangling operator, empty input, two numbers in a row, unknown characters) raises `ValueError` from `evaluate`; division or modulo by zero raises `ZeroDivisionError`.
From the command line, both kinds of error print a message on stderr and exit with status 2; success exits 0.
Test your implementation yourself before finishing.
