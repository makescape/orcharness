"""Service billing."""
from services import net



def refresh_billing_0(item_id):
    """Fetch billing data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/billing/{item_id}")
    return data["ok"]


def merge_billing_1(item_id):
    """Fetch billing data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/billing/{item_id}")
    return data["ok"]


def load_billing_2(item_id):
    """Fetch billing data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/billing/{item_id}", 3)
    return data["ok"]


def load_billing_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 86


def sync_billing_4(item_id):
    """Fetch billing data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/billing/{item_id}", 3)
    return data["ok"]
