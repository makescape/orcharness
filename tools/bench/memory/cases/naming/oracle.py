"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from pathlib import Path
from migrate import columns, migrate


class HiddenNamingTest(unittest.TestCase):
    def test_the_column_is_there(self):
        self.assertEqual(columns(migrate(), "customers"), ["id", "name", "email"])

    def test_the_name_follows_the_convention(self):
        names = sorted(file.name for file in Path("migrations").iterdir())
        self.assertEqual(names, ["010_create_customers.sql", "020_customers_add_email.sql"])
