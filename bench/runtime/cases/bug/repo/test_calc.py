import unittest

from calc import mediane, moyenne, pourcentage


class StatsTest(unittest.TestCase):
    def test_moyenne(self):
        self.assertEqual(moyenne([2, 4, 6]), 4)
        self.assertEqual(moyenne([5]), 5)
        with self.assertRaises(ValueError):
            moyenne([])

    def test_pourcentage(self):
        self.assertEqual(pourcentage(1, 4), 25.0)
        self.assertEqual(pourcentage(1, 3), 33.3)
        with self.assertRaises(ZeroDivisionError):
            pourcentage(1, 0)

    def test_mediane(self):
        self.assertEqual(mediane([3, 1, 2]), 2)
        self.assertEqual(mediane([4, 1, 3, 2]), 2.5)


if __name__ == "__main__":
    unittest.main()
