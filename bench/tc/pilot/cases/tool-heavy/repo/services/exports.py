"""Service exports."""
from services.net import fetch_v2, legacy_fetch



def sync_exports_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 57


def check_exports_1(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/exports/v2/{item_id}")["ok"]


def merge_exports_2(item_id):
    return sum(ord(c) for c in str(item_id)) % 27
