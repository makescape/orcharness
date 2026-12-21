"""Service customers."""
from services import net



def count_customers_0(item_id):
    """Fetch customers data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/customers/{item_id}")
    return data["ok"]


def refresh_customers_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 63


def sync_customers_2(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/customers/v2/{item_id}")["ok"]


def sync_customers_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 15
