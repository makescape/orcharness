"""Run with python3 -I -B tbench/test_journal_snapshot.py."""

import contextlib
import fcntl
import io
import os
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import journal_snapshot  # noqa: E402


class JournalSnapshot(unittest.TestCase):
    def setUp(self):
        directory = self.enterContext(tempfile.TemporaryDirectory())
        self.source = Path(directory) / "live.sqlite3"
        self.published = Path(directory) / "journal.sqlite3"
        self.writer = self.enterContext(contextlib.closing(sqlite3.connect(self.source)))
        self.writer.execute("PRAGMA journal_mode=WAL")
        self.writer.execute("CREATE TABLE events (payload BLOB)")

    def test_copies_15_mib_while_writes_commit_between_backup_steps(self):
        initial_rows = 3840
        with self.writer:
            self.writer.executemany("INSERT INTO events VALUES (zeroblob(3800))", [()] * initial_rows)
        self.writer.execute("PRAGMA wal_checkpoint(TRUNCATE)").fetchone()
        size_mib = self.source.stat().st_size / (1024 * 1024)
        self.assertGreaterEqual(size_mib, 15)
        self.assertLess(size_mib, 16)
        writer = self.writer
        commits = 0

        class WriteDuringBackup(sqlite3.Connection):
            def backup(self, target, *, pages, progress, sleep):
                def write_and_check(status, remaining, total):
                    nonlocal commits
                    progress(status, remaining, total)
                    with writer:
                        writer.execute("INSERT INTO events VALUES ('concurrent write')")
                    commits += 1

                super().backup(target, pages=pages, progress=write_and_check, sleep=sleep)

        connect = sqlite3.connect
        with mock.patch.object(sqlite3, "connect", side_effect=lambda *a, **kw:
                               connect(*a, factory=WriteDuringBackup, **kw)):
            started = time.monotonic()
            journal_snapshot.snapshot(self.source, self.published, journal_snapshot.PERIODIC_TIMEOUT)
            elapsed = time.monotonic() - started
        self.assertGreater(commits, 10)
        with contextlib.closing(sqlite3.connect(self.published)) as copy:
            self.assertEqual(copy.execute("PRAGMA integrity_check").fetchone(), ("ok",))
            self.assertEqual(copy.execute("SELECT count(*) FROM events").fetchone(), (initial_rows,))
        journal_snapshot.snapshot(self.source, self.published)
        with contextlib.closing(sqlite3.connect(self.published)) as copy:
            self.assertEqual(copy.execute("SELECT count(*) FROM events").fetchone(), (initial_rows + commits,))
        print(f"{size_mib:.2f} Mio copiés en {elapsed:.3f} s, {commits} écritures validées pendant la copie", flush=True)

    def test_periodic_timeout_preserves_last_good_copy_and_retries(self):
        with self.writer:
            self.writer.execute("INSERT INTO events VALUES ('before')")
        journal_snapshot.snapshot(self.source, self.published)
        before = self.published.read_bytes()
        with self.writer:
            self.writer.execute("INSERT INTO events VALUES ('after')")
        snapshot = journal_snapshot.snapshot

        def fail_then_retry(source, destination, timeout):
            if attempt.call_count == 1:
                # Expire at the first SQLite progress callback, after staging starts.
                with mock.patch.object(journal_snapshot.time, "monotonic", side_effect=[0, 0, timeout]):
                    snapshot(source, destination, timeout)
            else:
                self.assertEqual(self.published.read_bytes(), before)
                self.assertEqual(list(self.published.parent.glob(".journal-*")), [])
                snapshot(source, destination, timeout)

        argv = ["journal_snapshot.py", str(self.source), str(self.published), "--interval", "1"]
        with (mock.patch.object(sys, "argv", argv), mock.patch.object(journal_snapshot.signal, "signal"),
              mock.patch.object(journal_snapshot.time, "sleep", side_effect=[None, None, SystemExit(0)]),
              mock.patch.object(journal_snapshot, "snapshot", side_effect=fail_then_retry) as attempt,
              contextlib.redirect_stderr(io.StringIO()) as stderr):
            with self.assertRaises(SystemExit):
                journal_snapshot.main()
        self.assertEqual(attempt.call_args_list, [
            mock.call(self.source, self.published, journal_snapshot.PERIODIC_TIMEOUT),
        ] * 2)
        self.assertIn("Échec de la sauvegarde périodique du journal", stderr.getvalue())
        self.assertIn("dépasse 10 secondes", stderr.getvalue())
        with contextlib.closing(sqlite3.connect(self.published)) as copy:
            self.assertEqual(copy.execute("SELECT payload FROM events").fetchall(), [("before",), ("after",)])

    def test_final_timeout_is_reported_and_preserves_last_good_copy(self):
        journal_snapshot.snapshot(self.source, self.published)
        before = self.published.read_bytes()
        directory = os.open(self.published.parent, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(directory, fcntl.LOCK_EX)
            run = subprocess.run([sys.executable, journal_snapshot.__file__, self.source,
                                  self.published, "--timeout", "0.05"],
                                 capture_output=True, text=True, timeout=5)
        finally:
            os.close(directory)
        self.assertEqual(run.returncode, 1)
        self.assertIn("Échec de la sauvegarde finale du journal", run.stderr)
        self.assertIn("dépasse 0.05 secondes", run.stderr)
        self.assertEqual(self.published.read_bytes(), before)


if __name__ == "__main__":
    unittest.main()
