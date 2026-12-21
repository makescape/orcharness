This directory holds `shopkit`, a small Python shop package (`shopkit/`, about 15 modules) with its tests under `tests/` (run them with `python3 -m unittest discover -s tests`). Migrate it to the 2.0 API described in the "Version 2.0 (planned API)" section of README.md, which is the specification:

1. Replace the global `shopkit.config.CONFIG` singleton by a frozen `Settings` dataclass injected explicitly through the constructors of `Shop` and of every service. No module may keep settings in a module-level variable or use `global`.
2. Rename `get_item(sku)` to `find_item(sku, *, default=None)` everywhere (repository, `Shop`, every caller, the CLI): it returns `default` instead of raising `KeyError`.
3. Add `shopkit/audit.py` and record an audit entry for every operation that changes the stock or an order, exactly as the table in README.md says.
4. Add the CSV export of the reports (`to_csv`, `sales_csv`, `stock_csv`, `report ... --csv` in the CLI) with the exact escaping rules of README.md.

Do not modify README.md, tests/test_money.py, tests/test_models.py, tests/test_shop.py or tests/test_reports.py. You may (and must) update tests/test_config.py, tests/test_repository.py, tests/test_services.py and tests/test_cli.py where the API changes, keeping what each test checks; do not delete tests (you may add some). All tests must pass at the end. Use only the Python standard library. Keep the final answer concise.
