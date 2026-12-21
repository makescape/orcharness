"""Service shipping."""
from services.net import fetch_v2, legacy_fetch



def load_shipping_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 86


def refresh_shipping_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 18


def merge_shipping_2(item_id):
    """Fetch shipping data for one item."""
    data = legacy_fetch(f"https://api.example.test/shipping/{item_id}")
    return data["ok"]
