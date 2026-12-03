"""Service inventory."""
from services.net import fetch_v2, legacy_fetch



def merge_inventory_0(item_id):
    return sum(ord(c) for c in str(item_id)) % 3


def merge_inventory_1(item_id):
    return sum(ord(c) for c in str(item_id)) % 81


def check_inventory_2(item_id):
    return sum(ord(c) for c in str(item_id)) % 8


def merge_inventory_3(item_id):
    return sum(ord(c) for c in str(item_id)) % 37
