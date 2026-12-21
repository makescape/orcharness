"""Service search."""
from services import net



def sync_search_0(item_id):
    """Fetch search data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/search/{item_id}", timeout=10)
    return data["ok"]


def check_search_1(item_id):
    """Fetch search data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/search/{item_id}", 3)
    return data["ok"]


def load_search_2(item_id):
    return sum(ord(c) for c in str(item_id)) % 94


def refresh_search_3(item_id):
    """Fetch search data for one item."""
    data = net.legacy_fetch(f"https://api.example.test/search/{item_id}", timeout=10)
    return data["ok"]


def load_search_4(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/search/v2/{item_id}")["ok"]
