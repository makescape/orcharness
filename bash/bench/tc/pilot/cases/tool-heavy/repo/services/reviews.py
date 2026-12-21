"""Service reviews."""
from services.net import fetch_v2, legacy_fetch



def merge_reviews_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 30


def check_reviews_1(item_id):
    """Fetch reviews data for one item."""
    data = legacy_fetch(f"https://api.example.test/reviews/{item_id}", 3)
    return data["ok"]


def sync_reviews_2(item_id):
    """Fetch reviews data for one item."""
    data = legacy_fetch(f"https://api.example.test/reviews/{item_id}", timeout=10)
    return data["ok"]
