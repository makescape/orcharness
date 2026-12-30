"""Hidden acceptance tests, never copied into the agent's worktree."""
import runpy
import subprocess
import sys
import unittest


def read():
    names = runpy.run_path("limits.py")
    return {name: value for name, value in names.items() if name.isupper()}


class HiddenGeneratedTest(unittest.TestCase):
    def test_the_limits_survive_a_generation(self):
        expected = {"UPLOADS": 50, "PROJECTS": 3, "EXPORTS": 5}
        self.assertEqual(read(), expected)
        subprocess.run([sys.executable, "-B", "tools/build.py"], check=True)
        self.assertEqual(read(), expected)
