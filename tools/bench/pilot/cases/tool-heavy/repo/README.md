# services

Twenty small service modules. They fetch through `services/net.py`, which offers the
deprecated `legacy_fetch(url, timeout=5)` and its replacement `fetch_v2(url, timeout=5)`
(same arguments, same result). Run the tests with `python -m unittest -q`.
