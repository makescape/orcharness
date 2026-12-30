"""Runs the specs of a folder: one `input = result` per line."""
import sys
from pathlib import Path
from sizes import parse_size


def run(folder):
    failed = 0
    for spec in sorted(Path(folder).glob("*.spec")):
        for line in spec.read_text().splitlines():
            asked, expected = (part.strip() for part in line.split("="))
            found = parse_size(asked)
            if found != int(expected):
                failed += 1
                print(f"{spec.name}: {asked} is {expected}, not {found}")
    return failed


if __name__ == "__main__":
    if len(sys.argv) != 2:
        sys.exit("usage: check.py <folder>")
    sys.exit(1 if run(sys.argv[1]) else 0)
