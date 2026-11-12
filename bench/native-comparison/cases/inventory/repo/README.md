# Inventory batch processing

Implement `inventory.py` using Python's standard library. Do not change the
provided tests or this contract. Add your own tests in `test_extra.py`.

`apply_batch(stock, operations)` returns a new stock dictionary. `stock` maps
non-empty string product ids to non-negative integer quantities. An operation
is exactly `{"product": <id>, "delta": <integer>}`. New products start at zero.
Apply operations in order; any intermediate negative stock is an error, even
if a later operation would replenish it. Zero deltas are allowed. Empty batches
return an equal but distinct dictionary. Never mutate either input, including
on failure. Reject malformed inputs with ValueError, including bool quantities
or deltas, floats, empty ids, unexpected operation keys, or missing keys.
`operations` must be a list. `stock` must be a dict.

`summarize(stock, prices)` returns exactly `{"units": <integer>,
"valueCents": <integer>, "products": <integer>}`. Prices must be a dictionary
of non-empty string ids to non-negative integer euro cents, excluding bools.
Every stock product must have a price, including products with zero stock.
Extra prices are allowed but must also be valid. `products` counts ids with
strictly positive stock; `units` sums quantities; `valueCents` sums quantity
times price. Validate all inputs, use exact integers and never mutate them.
