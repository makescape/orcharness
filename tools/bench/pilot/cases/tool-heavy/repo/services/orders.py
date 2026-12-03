"""Service orders."""
from services.net import fetch_v2, legacy_fetch



def check_orders_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 3


def sync_orders_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 90


def refresh_orders_2(item_id):
    """Fetch orders data for one item."""
    data = legacy_fetch(f"https://api.example.test/orders/{item_id}")
    return data["ok"]
