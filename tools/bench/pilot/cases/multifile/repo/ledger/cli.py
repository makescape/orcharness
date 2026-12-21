"""python -m ledger.cli invoice.csv"""
import csv
import sys

from ledger.invoice import invoice_total
from ledger.report import format_total


def main(path):
    with open(path, newline="") as handle:
        lines = [(int(row[1]), row[2]) for row in csv.reader(handle) if row]
    print(format_total(invoice_total(lines)))


if __name__ == "__main__":
    main(sys.argv[1])
