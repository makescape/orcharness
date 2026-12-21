"""Network access of the services. Every call is recorded in CALLS."""
CALLS = []


def legacy_fetch(url, timeout=5):
    """Deprecated: use fetch_v2."""
    CALLS.append(("legacy", url, timeout))
    return {"url": url, "ok": True}


def fetch_v2(url, timeout=5):
    CALLS.append(("v2", url, timeout))
    return {"url": url, "ok": True}
