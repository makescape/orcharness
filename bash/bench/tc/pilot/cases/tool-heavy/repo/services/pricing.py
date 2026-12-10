"""Service pricing."""
from services.net import fetch_v2, legacy_fetch



def refresh_pricing_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 17


def refresh_pricing_1(item_id):
    """Fetch pricing data for one item."""
    data = legacy_fetch(f"https://api.example.test/pricing/{item_id}", 3)
    return data["ok"]


def count_pricing_2(item_id):
    """Fetch pricing data for one item."""
    data = legacy_fetch(f"https://api.example.test/pricing/{item_id}", 3)
    return data["ok"]


def load_pricing_3(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/pricing/v2/{item_id}")["ok"]
