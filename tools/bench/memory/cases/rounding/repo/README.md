# Invoices

`invoice_total(lines)` returns the total of an invoice in whole cents, tax included. A line is
`(quantity, unit_price_cents, tax_percent)`. An empty invoice totals 0. Amounts are integers: no float.
