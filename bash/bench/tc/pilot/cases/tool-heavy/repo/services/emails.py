"""Service emails."""
from services.net import fetch_v2, legacy_fetch



def merge_emails_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 95


def check_emails_1(item_id):
    # Already migrated: legacy_fetch is no longer used here.
    return fetch_v2(f"https://api.example.test/emails/v2/{item_id}")["ok"]


def sync_emails_2(item_id):
    """Fetch emails data for one item."""
    data = legacy_fetch(f"https://api.example.test/emails/{item_id}", timeout=10)
    return data["ok"]
