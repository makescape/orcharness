"""Service catalog."""
from services import net



def refresh_catalog_0(item_id):
    """Fetch catalog data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/catalog/{item_id}", 3)
    return data["ok"]


def refresh_catalog_1(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/catalog/v2/{item_id}")["ok"]


def sync_catalog_2(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/catalog/v2/{item_id}")["ok"]


def merge_catalog_3(item_id):
    """Fetch catalog data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/catalog/{item_id}")
    return data["ok"]


def count_catalog_4(item_id):
    return sum(ord(c) for c in str(item_id)) % 85
