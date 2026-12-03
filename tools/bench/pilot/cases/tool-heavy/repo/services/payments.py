"""Service payments."""
from services.net import fetch_v2, legacy_fetch



def load_payments_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 73


def merge_payments_1(item_id):
    """Fetch payments data for one item."""
    data = legacy_fetch(f"https://api.example.test/payments/{item_id}", timeout=10)
    return data["ok"]


def sync_payments_2(item_id):
    """Fetch payments data for one item."""
    data = legacy_fetch(f"https://api.example.test/payments/{item_id}")
    return data["ok"]


def load_payments_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 28


def merge_payments_4(item_id):
    return sum(ord(c) for c in str(item_id)) % 18
