"""Service fraud."""
from services.net import fetch_v2, legacy_fetch



def load_fraud_0(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/fraud/v2/{item_id}")["ok"]


def count_fraud_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 68


def load_fraud_2(item_id):
    """Fetch fraud data for one item."""
    data = legacy_fetch(f"https://api.example.test/fraud/{item_id}", timeout=10)
    return data["ok"]


def refresh_fraud_3(item_id):
    """Fetch fraud data for one item."""
    data = legacy_fetch(f"https://api.example.test/fraud/{item_id}", 3)
    return data["ok"]
