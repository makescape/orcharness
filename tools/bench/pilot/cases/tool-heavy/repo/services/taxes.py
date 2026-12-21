"""Service taxes."""
from services import net



def load_taxes_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 53


def count_taxes_1(item_id):
    """Fetch taxes data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/taxes/{item_id}", 3)
    return data["ok"]


def sync_taxes_2(item_id):
    """Fetch taxes data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/taxes/{item_id}", timeout=10)
    return data["ok"]


def load_taxes_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 58
