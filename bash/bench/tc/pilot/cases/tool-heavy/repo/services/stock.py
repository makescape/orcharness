"""Service stock."""
from services.net import fetch_v2, legacy_fetch



def count_stock_0(item_id):
    """Fetch stock data for one item."""
    data = legacy_fetch(f"https://api.example.test/stock/{item_id}")
    return data["ok"]


def merge_stock_1(item_id):
    """Fetch stock data for one item."""
    data = legacy_fetch(f"https://api.example.test/stock/{item_id}")
    return data["ok"]


def refresh_stock_2(item_id):
    """Fetch stock data for one item."""
    data = legacy_fetch(f"https://api.example.test/stock/{item_id}", 3)
    return data["ok"]


def sync_stock_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 70


def load_stock_4(item_id):
    return sum(ord(c) for c in str(item_id)) % 69
