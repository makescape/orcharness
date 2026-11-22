"""Publish a standalone copy of the live benchmark journal."""

import argparse
import os
import signal
import sqlite3
import sys
import tempfile
import time
from contextlib import closing
from pathlib import Path


def snapshot(source: Path, destination: Path) -> None:
    if not source.is_file():
        return
    deadline = time.monotonic() + 10

    def progress(status, remaining, total):
        if time.monotonic() >= deadline:
            raise TimeoutError("la sauvegarde du journal dépasse 10 secondes")

    # The staging file must be on the same filesystem as the published copy.
    with tempfile.TemporaryDirectory(prefix=".journal-", dir=destination.parent) as staging:
        temporary = Path(staging) / destination.name
        temporary.touch(mode=0o600)
        with closing(sqlite3.connect(source.resolve().as_uri() + "?mode=ro", uri=True)) as live:
            with closing(sqlite3.connect(temporary)) as copy:
                live.backup(copy, pages=128, progress=progress, sleep=0.05)
                copy.execute("PRAGMA journal_mode=DELETE")
                copy.execute("SELECT 1 FROM events LIMIT 1")
        os.replace(temporary, destination)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--interval", type=float)
    args = parser.parse_args()
    if args.interval is not None and args.interval <= 0:
        parser.error("--interval doit être strictement positif")

    def stop(_signum, _frame):
        raise SystemExit(0)

    if args.interval is not None:
        signal.signal(signal.SIGTERM, stop)
    while True:
        if args.interval is not None:
            time.sleep(args.interval)
        try:
            snapshot(args.source, args.destination)
        except (OSError, sqlite3.Error) as error:
            print(f"Échec de la sauvegarde du journal : {error}", file=sys.stderr, flush=True)
            if args.interval is None:
                return 1
        else:
            if args.interval is None:
                return 0


if __name__ == "__main__":
    sys.exit(main())
