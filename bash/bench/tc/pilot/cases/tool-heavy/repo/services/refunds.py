"""Service refunds."""
from services.net import fetch_v2, legacy_fetch



def count_refunds_0(item_id):
    """Fetch refunds data for one item."""
    data = legacy_fetch(f"https://api.example.test/refunds/{item_id}", timeout=10)
    return data["ok"]


def merge_refunds_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 72


def check_refunds_2(item_id):
    """Fetch refunds data for one item."""
    data = legacy_fetch(f"https://api.example.test/refunds/{item_id}", timeout=10)
    return data["ok"]


def sync_refunds_3(item_id):
    """Fetch refunds data for one item."""
    data = legacy_fetch(f"https://api.example.test/refunds/{item_id}", 3)
    return data["ok"]
