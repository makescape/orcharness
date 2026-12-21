# Sliding-window rate limiter

`Limiter(limit, window, clock)` admits at most `limit` requests per key over any window of `window` seconds.

- `limit`: an `int` ≥ 1. `window`: an `int` or `float` > 0. `clock`: a zero-argument callable returning the current
  time in seconds. A `bool` is never accepted as a number. Invalid arguments raise `ValueError`.
- `allow(key) -> bool`: reads the clock once. A request at time `t` is admitted when fewer than `limit` admitted
  requests of that key happened in the half-open window `(t - window, t]`. An admitted request is recorded at `t`;
  a refused one is not recorded and never delays later requests.
- `remaining(key) -> int`: how many requests `allow` would admit right now, without recording anything.
- `retry_after(key) -> float`: seconds until `allow(key)` would admit a request; `0.0` when it would admit one now.
- Keys are independent. The clock must never go backwards: a time lower than the last one read by this limiter
  raises `ValueError` and changes nothing.
