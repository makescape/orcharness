"""Service loyalty."""
from services import net



def check_loyalty_0(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/loyalty/v2/{item_id}")["ok"]


def check_loyalty_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 12


def check_loyalty_2(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return net.fetch_v2(f"https://api.example.test/loyalty/v2/{item_id}")["ok"]


def check_loyalty_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 46
