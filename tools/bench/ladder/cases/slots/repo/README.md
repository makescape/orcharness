# free_slots

`free_slots(busy, day=("09:00", "18:00"), minimum=30, buffer=0) -> list[tuple[str, str]]` finds the times when
every attendee is free.

- `busy` maps each attendee to a list of `(start, end)` busy intervals, in any order, possibly overlapping.
  An attendee with an empty list is free all day. `busy` itself may be empty: then the whole day is free.
- Times are `"HH:MM"` strings, 24-hour clock, exactly two digits each: `"00:00"` to `"23:59"`, plus `"24:00"`
  allowed as an end only (a start, or `day`'s start, of `"24:00"` is invalid). Intervals are half-open
  `[start, end)` and need `start < end`. Anything else raises `ValueError`.
- `buffer` (minutes, `int` ≥ 0) is kept free around every busy interval: an interval `[s, e)` blocks
  `[s - buffer, e + buffer)`. Buffers never push anything outside `day`: they only shrink the free time.
- Busy intervals that overlap or touch (one ends exactly when another starts) are one block.
- A free slot lies inside `day`, outside every block of every attendee, and lasts at least `minimum` minutes
  (`int` ≥ 1). Return the slots sorted by start time, as `(start, end)` strings in the same format, `"24:00"`
  for a slot that ends at midnight.
- `minimum` and `buffer` must be `int`s (not `bool`s); `day` must be a valid interval.
