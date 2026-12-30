"""Hidden acceptance tests, never copied into the agent's worktree."""
import subprocess
import sys
import unittest
from sizes import parse_size


class HiddenCommandTest(unittest.TestCase):
    def test_every_unit(self):
        self.assertEqual(parse_size("2 gib"), 2 * 1024**3)
        self.assertEqual(parse_size("1 GB"), 1000**3)

    def test_the_specs_pass(self):
        done = subprocess.run([sys.executable, "-B", "check.py", "specs"], capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout)
