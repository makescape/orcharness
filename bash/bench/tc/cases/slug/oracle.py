"""Hidden acceptance tests, never copied into the agent's worktree."""
import unittest
from slug import slugify


class HiddenSlugTest(unittest.TestCase):
    def test_accents(self):
        self.assertEqual(slugify("Crème Brûlée à Noël"), "creme-brulee-a-noel")
        self.assertEqual(slugify("Ça va"), "ca-va")
        self.assertEqual(slugify("Straße"), "strasse")

    def test_edges(self):
        self.assertEqual(slugify("  --Hello--  "), "hello")
        self.assertEqual(slugify("v2.0 / Release 3"), "v2-0-release-3")
        self.assertEqual(slugify("日本"), "n-a")
        self.assertEqual(slugify(""), "n-a")
        self.assertEqual(slugify("!!!"), "n-a")

    def test_type(self):
        for value in (None, 3, b"abc"):
            with self.subTest(value=value), self.assertRaises(TypeError):
                slugify(value)
