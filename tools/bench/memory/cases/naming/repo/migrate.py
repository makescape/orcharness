"""Applies the SQL files of migrations/ in the order of their names."""
import sqlite3
from pathlib import Path


def migrate(folder="migrations"):
    base = sqlite3.connect(":memory:")
    for file in sorted(Path(folder).glob("*.sql")):
        base.executescript(file.read_text())
    return base


def columns(base, table):
    return [row[1] for row in base.execute(f"PRAGMA table_info({table})")]
