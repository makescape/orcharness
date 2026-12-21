"""Service discounts."""
from services import net



def sync_discounts_0(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/discounts/v2/{item_id}")["ok"]


def sync_discounts_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 71


def check_discounts_2(item_id):
    return sum(ord(c) for c in str(item_id)) % 96


def load_discounts_3(item_id):
    """Fetch discounts data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/discounts/{item_id}")
    return data["ok"]
