In this small package `shop/`, rename the function `calc_total_price` to `compute_order_total` everywhere: its definition, every call/import/use in the code, the tests, and the documentation (`README.md`, `docs/`).
Other identifiers that merely start with the same prefix (for example `calc_total_price_cached`) are different names and must keep their names.
The behavior must not change: `python3 -m unittest discover -s tests` must pass after the rename (update the tests to use the new name).
