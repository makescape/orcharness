# ledger

A tiny invoicing package: parse amounts, total invoice lines, print a report.

- `ledger/money.py`: parsing of amounts written as text (`"12.34"`).
- `ledger/invoice.py`: line and invoice totals.
- `ledger/report.py`: the printed total.
- `ledger/cli.py`: `python -m ledger.cli invoice.csv` prints the report of a CSV file
  whose rows are `label,quantity,unit_price`.

Run the tests with `python -m unittest -q`.
