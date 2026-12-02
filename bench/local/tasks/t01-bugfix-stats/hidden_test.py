import os, sys, unittest
sys.path.insert(0, os.environ["WORKDIR"])
import stats


class H(unittest.TestCase):
    def test_mean(self):
        self.assertEqual(stats.mean([10]), 10)
        self.assertAlmostEqual(stats.mean([0.1, 0.2, 0.3]), 0.2)
        with self.assertRaises(ValueError):
            stats.mean(iter([]))

    def test_median(self):
        self.assertEqual(stats.median([5]), 5)
        self.assertEqual(stats.median([1, 2]), 1.5)
        self.assertEqual(stats.median([9, 1, 5, 7, 3, 11]), 6)
        with self.assertRaises(ValueError):
            stats.median([])

    def test_mode(self):
        self.assertEqual(stats.mode([5, 5, 2, 2, 9]), 2)
        self.assertEqual(stats.mode([7]), 7)
        self.assertEqual(stats.mode([4, 4, 4, 1, 1, 1, 1, 9, 9, 9, 9]), 1)
        with self.assertRaises(ValueError):
            stats.mode([])

    def test_stdev(self):
        self.assertAlmostEqual(stats.stdev([1, 3]), 2 ** 0.5)
        with self.assertRaises(ValueError):
            stats.stdev([])
