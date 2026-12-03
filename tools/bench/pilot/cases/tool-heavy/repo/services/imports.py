"""Service imports."""
from services import net



def load_imports_0(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/imports/v2/{item_id}")["ok"]


def sync_imports_1(item_id):
    """Fetch imports data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/imports/{item_id}")
    return data["ok"]


def count_imports_2(item_id):
    return sum(ord(c) for c in str(item_id)) % 55


def sync_imports_3(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/imports/v2/{item_id}")["ok"]
