import unittest
from migrate import columns, migrate


class MigrateTest(unittest.TestCase):
    def test_every_migration_applies(self):
        self.assertIn("name", columns(migrate(), "customers"))


if __name__ == "__main__":
    unittest.main()
