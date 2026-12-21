# split

`split(total: str, weights: dict[str, int], exponent: int = 2) -> dict[str, str]` splits an amount between people
in proportion to their weights, to the cent (or to the minor unit of the currency), and never loses or creates a
minor unit.

- `total` is a decimal string (`"100"`, `"-12.30"`, `"0.005"` with `exponent=3`). It must have at most `exponent`
  decimal places: `"1.005"` with `exponent=2` raises `ValueError`, nothing is rounded. Anything that is not such a
  string (a `float`, `"1e3"`, `"abc"`, `" 1"`) raises `ValueError`.
- `exponent` is the number of decimal places of the currency: an `int` from 0 to 4 (0 for yen, 3 for dinar).
- `weights` maps a non-empty name to an `int` ≥ 0 (a `bool` is not accepted). At least one weight must be > 0.
  A person with weight 0 gets zero.
- Allocation, largest remainder method, on the absolute value of the total in minor units:
  1. Each person first gets `floor(units × weight / sum of weights)`.
  2. The minor units left over go one each to the people with the largest fractional remainders.
  3. Equal remainders: the larger weight first, then the name in ascending order.
  A negative total (a refund) is allocated as its absolute value, then every share is negated.
- Shares are formatted with exactly `exponent` decimals (`"3.30"`, `"-0.01"`, `"7"` for exponent 0) and a zero
  share is always written without a sign (`"0.00"`). The shares always add up to `total` exactly.
- Every name of `weights` is in the result.
