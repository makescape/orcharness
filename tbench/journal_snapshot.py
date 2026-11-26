"""Publish a standalone copy of the live benchmark journal."""

import argparse
import fcntl
import math
import os
import signal
import sqlite3
import sys
import tempfile
import time
from contextlib import closing
from pathlib import Path


PERIODIC_TIMEOUT = 10
FINAL_TIMEOUT = 120


def snapshot(source: Path, destination: Path, timeout: float = FINAL_TIMEOUT) -> None:
    deadline = time.monotonic() + timeout

    def progress(*_):
        if time.monotonic() >= deadline:
            raise TimeoutError(f"la sauvegarde du journal dépasse {timeout:g} secondes")

    # A final copy after cancellation can overlap the periodic worker. Start
    # reading only after the previous publisher has finished to avoid going backwards.
    directory = os.open(destination.parent, os.O_RDONLY | os.O_DIRECTORY)
    try:
        while True:
            progress()
            try:
                fcntl.flock(directory, fcntl.LOCK_EX | fcntl.LOCK_NB)
                break
            except BlockingIOError:
                time.sleep(0.05)
        # The staging file must be on the same filesystem as the published copy.
        with tempfile.TemporaryDirectory(prefix=".journal-", dir=destination.parent) as staging:
            temporary = Path(staging) / destination.name
            temporary.touch(mode=0o600)
            with closing(sqlite3.connect(source.resolve().as_uri() + "?mode=ro", uri=True, timeout=0.1)) as live:
                # Pin the committed WAL view so writes between backup steps do not restart the copy.
                live.execute("BEGIN")
                live.execute("SELECT 1 FROM events LIMIT 1").fetchone()
                with closing(sqlite3.connect(temporary)) as copy:
                    live.backup(copy, pages=128, progress=progress, sleep=0.05)
                    copy.execute("PRAGMA journal_mode=DELETE")
            progress()
            os.replace(temporary, destination)
    finally:
        os.close(directory)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--interval", type=float)
    parser.add_argument("--timeout", type=float)
    args = parser.parse_args()
    for option in ("interval", "timeout"):
        value = getattr(args, option)
        if value is not None and (not math.isfinite(value) or value <= 0):
            parser.error(f"--{option} doit être fini et strictement positif")
    periodic = args.interval is not None
    timeout = args.timeout or (PERIODIC_TIMEOUT if periodic else FINAL_TIMEOUT)

    def stop(_signum, _frame):
        raise SystemExit(0)

    if periodic:
        signal.signal(signal.SIGTERM, stop)
    while True:
        if periodic:
            time.sleep(args.interval)
        try:
            if periodic and not args.source.is_file():
                continue
            snapshot(args.source, args.destination, timeout)
        except (OSError, sqlite3.Error) as error:
            phase = "périodique" if periodic else "finale"
            print(f"Échec de la sauvegarde {phase} du journal : {error}", file=sys.stderr, flush=True)
            if not periodic:
                return 1
        else:
            if not periodic:
                return 0


if __name__ == "__main__":
    sys.exit(main())
