"""Service delivery."""
from services.net import fetch_v2, legacy_fetch



def count_delivery_0(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/delivery/v2/{item_id}")["ok"]


def merge_delivery_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 38


def refresh_delivery_2(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/delivery/v2/{item_id}")["ok"]


def refresh_delivery_3(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/delivery/v2/{item_id}")["ok"]
