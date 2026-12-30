"""Sizes as people write them."""

UNITS = {"B": 1, "KB": 1000, "MB": 1000**2, "GB": 1024**3, "KIB": 1024, "MIB": 1024**2, "GIB": 1000 * 1024**2}


def parse_size(text):
    number, unit = text.split()
    return int(number) * UNITS[unit.upper()]
